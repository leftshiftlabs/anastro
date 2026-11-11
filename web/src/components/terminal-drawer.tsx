// The terminal drawer under the chat follows T3 Code's ThreadTerminalDrawer,
// PersistentThreadTerminals and PanelLayoutControls (MIT; see THIRD_PARTY_NOTICES.md).
import { useQuery } from "@tanstack/react-query";
import { ChevronDown, PanelBottomIcon } from "lucide-react";
import { lazy, type PointerEvent as ReactPointerEvent, type ReactNode, Suspense, useEffect, useEffectEvent, useLayoutEffect, useRef, useState } from "react";
import { useMachineAction } from "@/api/machines";
import { machineQuery, machinesQuery } from "@/api/queries";
import type { Machine } from "@/api/types";
import { MOD, mod } from "@/lib/shortcuts";
import { DRAWER_HEIGHT, drawerOf, useUi } from "@/lib/store";
import { terminalMachine } from "@/lib/terminals";
import { MachineDot } from "./state";
import { Button } from "./ui/button";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "./ui/menu";
import { Rows } from "./ui/skeleton";
import { Toggle } from "./ui/toggle";
import { Tooltip, TooltipPopup, TooltipTrigger } from "./ui/tooltip";

// xterm.js is much of the bundle: load it when the drawer opens.
const Terminal = lazy(() => import("./terminal").then((m) => ({ default: m.Terminal })));

export const TERMINAL_DRAWER_SHORTCUT = `${MOD}J`;

export const MIN_DRAWER_HEIGHT = 180;
const MAX_DRAWER_HEIGHT_RATIO = 0.75;
/** What the drawer leaves the column above it, for the header and the composer. */
const MIN_CHAT_HEIGHT = 240;
const DRAG_HEIGHT_PROPERTY = "--terminal-drawer-drag-height";

/** T3 Code's: at most three quarters of the window, and what the column leaves the chat; 180px at least. */
export function drawerMaxHeight(viewport: number, column?: number): number {
  const windowCap = Math.max(MIN_DRAWER_HEIGHT, Math.floor(viewport * MAX_DRAWER_HEIGHT_RATIO));
  if (column === undefined) return windowCap;
  return Math.max(MIN_DRAWER_HEIGHT, Math.min(windowCap, column - MIN_CHAT_HEIGHT));
}

export function clampDrawerHeight(height: number, max: number): number {
  const safe = Number.isFinite(height) ? height : DRAWER_HEIGHT;
  return Math.min(Math.max(Math.round(safe), MIN_DRAWER_HEIGHT), max);
}

/** The machines the drawer can show: in a thread, its attached ones; outside, the one shown. */
function useDrawerMachines(): Machine[] | undefined {
  const thread = useUi((s) => s.thread);
  const shown = useUi((s) => s.inspector.machine);
  const attached = useQuery({ ...machinesQuery({ thread: thread ?? "" }), enabled: !!thread });
  const one = useQuery({ ...machineQuery(shown ?? ""), enabled: !thread && !!shown });
  const machines = thread ? attached.data : shown ? (one.data ? [one.data] : undefined) : [];
  return machines?.filter((m) => m.state !== "destroyed");
}

/** The machine the drawer shows: the one you picked for it; else a running one, the one shown first; else the one shown, as it is. */
function useDrawerMachine(): { machines: Machine[] | undefined; machine?: Machine } {
  const machines = useDrawerMachines();
  const shown = useUi((s) => s.inspector.machine);
  const picked = useUi((s) => drawerOf(s).machine);
  const machine =
    machines && (machines.find((m) => m.id === picked) ?? terminalMachine(machines, shown) ?? machines.find((m) => m.id === shown) ?? machines[0]);
  return { machines, machine };
}

/** Shows or hides the terminal drawer, in the chat's header (T3 Code's terminal toggle). */
export function TerminalDrawerToggle() {
  const open = useUi((s) => drawerOf(s).open);
  const toggle = useUi((s) => s.toggleDrawer);
  const available = (useDrawerMachines()?.length ?? 0) > 0;
  return (
    <Tooltip>
      <TooltipTrigger render={<span className="flex shrink-0" />}>
        <Toggle
          className="shrink-0"
          pressed={open && available}
          onPressedChange={toggle}
          aria-label="Toggle terminal drawer"
          variant="ghost"
          size="sm"
          disabled={!available}
        >
          <PanelBottomIcon className="size-4" />
        </Toggle>
      </TooltipTrigger>
      <TooltipPopup side="bottom">
        {available ? `Toggle terminal drawer (${TERMINAL_DRAWER_SHORTCUT})` : "Terminal drawer is unavailable"}
      </TooltipPopup>
    </Tooltip>
  );
}

/** Which of the thread's machines the drawer is on, when it has several. */
function MachinePicker({ machines, machine }: { machines: Machine[]; machine: Machine }) {
  const setDrawer = useUi((s) => s.setDrawer);
  return (
    <Menu>
      <MenuTrigger
        render={
          <button
            type="button"
            aria-label={`Terminal machine: ${machine.name}`}
            className="flex h-full cursor-pointer items-center gap-1 px-1.5 py-0.5 text-2xs text-foreground/90 transition-colors hover:bg-accent"
          />
        }
      >
        <span className="max-w-32 truncate font-mono">{machine.name}</span>
        <ChevronDown className="size-3 shrink-0" />
      </MenuTrigger>
      <MenuPopup align="end">
        {machines.map((m) => (
          <MenuItem key={m.id} onClick={() => setDrawer({ machine: m.id })}>
            <MachineDot state={m.state} />
            <span className="font-mono text-xs">{m.name}</span>
            <span className="ml-auto text-xs text-muted-foreground">{m.state}</span>
          </MenuItem>
        ))}
      </MenuPopup>
    </Menu>
  );
}

function Stopped({ machine: m, picker }: { machine: Machine; picker?: ReactNode }) {
  const act = useMachineAction();
  return (
    <div className="relative flex min-h-0 flex-1 flex-col items-center justify-center gap-3 px-4 py-6 text-center text-muted-foreground text-sm">
      {picker && (
        <div className="absolute top-2 right-2 inline-flex items-center overflow-hidden rounded-md border border-border/80 bg-background shadow-xs">
          {picker}
        </div>
      )}
      <p>
        {m.name} is {m.state}.
      </p>
      {m.desired_state !== "running" && (
        <Button size="xs" variant="outline" onClick={() => act.mutate({ kind: "resume", machine: m })}>
          Resume
        </Button>
      )}
    </div>
  );
}

/**
 * The terminal drawer under the chat (§15.2), as T3 Code's: the terminals of
 * the thread's machine (outside threads, the machine shown), toggled by
 * mod+J or the header's button, resized by dragging its top edge, its height
 * kept per thread. Closing it keeps the shells.
 */
export function TerminalDrawer() {
  const thread = useUi((s) => s.thread);
  const { open, height } = useUi((s) => drawerOf(s));
  const setDrawer = useUi((s) => s.setDrawer);
  const { machines, machine } = useDrawerMachine();
  const available = (machines?.length ?? 0) > 0;
  const ref = useRef<HTMLElement>(null);
  const [layout, setLayout] = useState<{ viewport: number; column?: number }>(() => ({ viewport: window.innerHeight }));
  const max = drawerMaxHeight(layout.viewport, layout.column);
  const shown = clampDrawerHeight(height, max);
  // A drag only writes the drawer's style; the store hears the height once, at pointerup.
  const drag = useRef<{ pointer: number; y: number; start: number; height: number } | null>(null);

  const onKey = useEffectEvent((e: KeyboardEvent) => {
    if (e.defaultPrevented || e.isComposing || !mod(e) || e.altKey || e.shiftKey || e.code !== "KeyJ") return;
    if (!open && !available) return;
    e.preventDefault();
    e.stopPropagation();
    if (!e.repeat) useUi.getState().toggleDrawer();
  });
  useEffect(() => {
    const listener = (e: KeyboardEvent) => onKey(e);
    window.addEventListener("keydown", listener, true);
    return () => window.removeEventListener("keydown", listener, true);
  }, []);

  useLayoutEffect(() => {
    if (!open || !available) return;
    const measure = () => setLayout({ viewport: window.innerHeight, column: ref.current?.parentElement?.clientHeight || undefined });
    measure();
    window.addEventListener("resize", measure);
    return () => window.removeEventListener("resize", measure);
  }, [open, available]);

  if (!open || !available || !machines) return null;

  const onPointerDown = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    e.preventDefault();
    e.currentTarget.setPointerCapture(e.pointerId);
    drag.current = { pointer: e.pointerId, y: e.clientY, start: shown, height: shown };
  };
  const onPointerMove = (e: ReactPointerEvent<HTMLDivElement>) => {
    const d = drag.current;
    if (!d || d.pointer !== e.pointerId) return;
    e.preventDefault();
    const next = clampDrawerHeight(d.start + (d.y - e.clientY), max);
    if (next === d.height) return;
    d.height = next;
    ref.current?.style.setProperty(DRAG_HEIGHT_PROPERTY, `${next}px`);
  };
  const onPointerEnd = (e: ReactPointerEvent<HTMLDivElement>) => {
    const d = drag.current;
    if (!d || d.pointer !== e.pointerId) return;
    drag.current = null;
    if (e.currentTarget.hasPointerCapture(e.pointerId)) e.currentTarget.releasePointerCapture(e.pointerId);
    ref.current?.style.removeProperty(DRAG_HEIGHT_PROPERTY);
    // A drag that ends where it started keeps the height you had, which may be more than there's room for now.
    if (d.height !== d.start && d.height !== height) setDrawer({ height: d.height });
  };

  const picker = machine && machines.length > 1 ? <MachinePicker machines={machines} machine={machine} /> : undefined;
  return (
    <aside
      ref={ref}
      aria-label="Terminal drawer"
      data-terminal-drawer
      className="relative flex min-w-0 shrink-0 flex-col overflow-hidden border-t border-border/80 bg-background"
      style={{ height: `var(${DRAG_HEIGHT_PROPERTY}, ${shown}px)` }}
    >
      <div
        role="separator"
        aria-orientation="horizontal"
        aria-label="Resize the terminal drawer"
        className="absolute inset-x-0 top-0 z-30 h-1.5 cursor-row-resize touch-none any-pointer-coarse:h-4"
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        onPointerUp={onPointerEnd}
        onPointerCancel={onPointerEnd}
        onLostPointerCapture={onPointerEnd}
      />
      {machine?.state === "running" ? (
        <Suspense
          fallback={
            <div className="p-4">
              <Rows n={3} />
            </div>
          }
        >
          <Terminal key={machine.id} machine={machine.id} thread={thread} leading={picker} />
        </Suspense>
      ) : (
        machine && <Stopped machine={machine} picker={picker} />
      )}
    </aside>
  );
}
