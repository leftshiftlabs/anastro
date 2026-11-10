// The right panel's tab strip and empty state follow T3 Code's RightPanelTabs
// and PanelLayoutControls (MIT; see THIRD_PARTY_NOTICES.md).
import { useQuery } from "@tanstack/react-query";
import { FileDiff, Files, Hexagon, PanelRightIcon, type LucideIcon, TerminalSquare } from "lucide-react";
import { lazy, type ReactNode, Suspense, useEffect, useEffectEvent, useState } from "react";
import { useMachineAction } from "@/api/machines";
import { machineQuery, machinesQuery, membersQuery, projectsQuery } from "@/api/queries";
import type { Machine } from "@/api/types";
import { type InspectorTab, useUi } from "@/lib/store";
import { cn } from "@/lib/utils";
import { MachineDetails } from "./machine";
import { Button } from "./ui/button";
import { Kbd } from "./ui/kbd";
import { ScrollArea } from "./ui/scroll-area";
import { Rows } from "./ui/skeleton";
import { Toggle } from "./ui/toggle";
import { Tooltip, TooltipPopup, TooltipTrigger } from "./ui/tooltip";

// xterm.js and Pierre's views are most of the bundle: load them when their tab opens.
const Terminal = lazy(() => import("./terminal").then((m) => ({ default: m.Terminal })));
const DiffPanel = lazy(() => import("./diff-panel").then((m) => ({ default: m.DiffPanel })));
const FilesPanel = lazy(() => import("./files-panel").then((m) => ({ default: m.FilesPanel })));

const mac = typeof navigator !== "undefined" && /Mac|iPhone|iPad/.test(navigator.platform);
const MOD = mac ? "⌘" : "Ctrl+";
const ALT = mac ? "⌥" : "Alt+";

export const INSPECTOR_TABS: { id: InspectorTab; label: string; icon: LucideIcon; key: string; shortcut?: string }[] = [
  { id: "diff", label: "Diff", icon: FileDiff, key: "D", shortcut: `${MOD}D` },
  { id: "files", label: "Files", icon: Files, key: "F" },
  { id: "term", label: "Terminal", icon: TerminalSquare, key: "T", shortcut: `${MOD}J` },
  { id: "machine", label: "Machine", icon: Hexagon, key: "M" },
];

export const PANEL_SHORTCUT = `${MOD}${ALT}B`;

/** Typing in a field, the composer or a terminal keeps its keys. */
export function typingIn(target: EventTarget | null): boolean {
  return (
    target instanceof Element &&
    target.closest('input, textarea, select, [contenteditable]:not([contenteditable="false"])') !== null
  );
}

/**
 * The panel's shortcuts, on the window: mod+D toggles the diff, mod+J the
 * terminal (each hides the panel when it already shows it), mod+Alt+B shows
 * or hides the panel. Mounted by the shell, so they work with the panel closed.
 */
export function useInspectorShortcuts() {
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.isComposing || !(e.metaKey || e.ctrlKey) || e.shiftKey) return;
      if (typingIn(e.composedPath()[0] ?? e.target)) return;
      const ui = useUi.getState();
      if (e.altKey && e.code === "KeyB") ui.togglePanel();
      else if (!e.altKey && e.code === "KeyD") ui.toggleTab("diff");
      else if (!e.altKey && e.code === "KeyJ") ui.toggleTab("term");
      else return;
      e.preventDefault();
      e.stopPropagation();
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, []);
}

/** Shows or hides the right panel; the chat header can place it too. */
export function RightPanelToggle({ className }: { className?: string }) {
  const open = useUi((s) => s.panel.open);
  const toggle = useUi((s) => s.togglePanel);
  return (
    <Tooltip>
      <TooltipTrigger render={<span className={cn("flex shrink-0", className)} />}>
        <Toggle
          className="shrink-0"
          pressed={open}
          onPressedChange={toggle}
          aria-label="Toggle right panel"
          data-right-panel-toggle
          variant="ghost"
          size="sm"
        >
          <PanelRightIcon className="size-4" />
        </Toggle>
      </TooltipTrigger>
      <TooltipPopup side="bottom">Toggle right panel ({PANEL_SHORTCUT})</TooltipPopup>
    </Tooltip>
  );
}

function PanelTab({ tab, active, onSelect }: { tab: (typeof INSPECTOR_TABS)[number]; active: boolean; onSelect: () => void }) {
  const Icon = tab.icon;
  return (
    <Tooltip>
      <TooltipTrigger
        render={
          <button
            type="button"
            role="tab"
            aria-selected={active}
            data-active-tab={active}
            onClick={onSelect}
            className={cn(
              "group/tab flex h-6 max-w-36 shrink-0 cursor-pointer items-center gap-1 rounded-md pr-2 pl-1.5 text-xs outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring",
              active ? "bg-accent text-foreground" : "text-muted-foreground hover:bg-accent/60 hover:text-foreground",
            )}
          />
        }
      >
        <span className="flex size-4 shrink-0 items-center justify-center">
          <Icon className="size-3 shrink-0" />
        </span>
        <span className="truncate">{tab.label}</span>
      </TooltipTrigger>
      <TooltipPopup>
        {tab.label}
        {tab.shortcut ? ` (${tab.shortcut})` : ""}
      </TooltipPopup>
    </Tooltip>
  );
}

// Letters are the open dialog's or menu's while one is (T3 Code's launcher).
const SHORTCUT_BLOCKING_LAYERS = [
  '[data-slot="dialog-popup"]',
  '[data-slot="alert-dialog-popup"]',
  '[data-slot="command-dialog-popup"]',
  '[data-slot="menu-popup"]',
  '[data-slot="select-popup"]',
  '[data-slot="popover-popup"]',
  '[data-slot="combobox-popup"]',
  '[data-slot="autocomplete-popup"]',
].join(",");

/** Which of the thread's machines a tab can show first, and why it can't when none. */
const SURFACE_NEEDS: Record<InspectorTab, { fits: (m: Machine) => boolean; hint: string }> = {
  diff: { fits: (m) => !!m.workspace, hint: "Available for a machine with a workspace." },
  files: { fits: (m) => !!m.workspace, hint: "Available for a machine with a workspace." },
  term: { fits: (m) => m.state === "running", hint: "Available when a machine is running." },
  machine: { fits: () => true, hint: "Available when the thread has a machine." },
};

// Module-level, so React runs it on mount and unmount only; the composer keeps a caret it has.
function focusOnMount(node: HTMLDivElement | null) {
  if (node && !typingIn(document.activeElement)) node.focus();
}

/**
 * T3 Code's "Open a surface": the tabs, by letter, while no machine is
 * selected; each opens on the first of the thread's machines it can show,
 * and is greyed out, saying why, while none.
 */
function RightPanelEmptyState() {
  const inspect = useUi((s) => s.inspect);
  const tab = useUi((s) => s.inspector.tab);
  const thread = useUi((s) => s.thread);
  const machines = useQuery({ ...machinesQuery({ thread: thread ?? "" }), enabled: !!thread });
  const live = (machines.data ?? []).filter((m) => m.state !== "destroyed");
  const actions = INSPECTOR_TABS.map((t) => {
    const m = live.find(SURFACE_NEEDS[t.id].fits);
    return { ...t, available: !!m, open: () => inspect(t.id, m?.id) };
  });
  const available = actions.filter((a) => a.available);
  const [highlight, setHighlight] = useState(-1);
  const highlighted = available.length === 0 ? -1 : Math.min(highlight, available.length - 1);
  const shortcut = useEffectEvent((e: KeyboardEvent) => {
    if (e.defaultPrevented || e.isComposing || e.metaKey || e.ctrlKey || e.altKey) return;
    const a = available.find((x) => x.key.toLowerCase() === e.key.toLowerCase());
    if (!a || document.querySelector(SHORTCUT_BLOCKING_LAYERS)) return;
    if (typingIn(e.composedPath()[0] ?? e.target)) return;
    e.preventDefault();
    e.stopPropagation();
    a.open();
  });
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => shortcut(e);
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, []);
  const n = available.length;
  return (
    <div
      ref={focusOnMount}
      tabIndex={0}
      aria-label="Open a surface"
      onKeyDown={(e) => {
        if (e.defaultPrevented || e.metaKey || e.ctrlKey || e.altKey || n === 0) return;
        if (e.key === "ArrowDown" || e.key === "ArrowRight") {
          e.preventDefault();
          setHighlight((highlighted + 1) % n);
        } else if (e.key === "ArrowUp" || e.key === "ArrowLeft") {
          e.preventDefault();
          setHighlight(highlighted === -1 ? n - 1 : (highlighted - 1 + n) % n);
        } else if (e.key === "Enter" && e.target === e.currentTarget && highlighted !== -1) {
          e.preventDefault();
          available[highlighted].open();
        }
      }}
      className="flex min-h-0 flex-1 items-center justify-center overflow-y-auto px-6 pb-(--workspace-topbar-height) outline-none"
    >
      <div className="w-full max-w-xs py-6">
        <h3 className="mb-3 text-center font-medium text-foreground text-sm">Open a surface</h3>
        <div className="flex flex-col gap-0.5">
          {actions.map((a) => {
            const Icon = a.icon;
            const i = available.indexOf(a);
            return a.available ? (
              <div
                key={a.id}
                className="group relative"
                onMouseEnter={() => setHighlight(i)}
                onMouseLeave={() => setHighlight((h) => (h === i ? -1 : h))}
              >
                <button
                  type="button"
                  onClick={a.open}
                  aria-pressed={tab === a.id}
                  className={cn(
                    "flex h-8 w-full cursor-pointer items-center gap-2.5 rounded-(--control-radius) px-2.5 text-left text-sm transition-colors group-hover:bg-accent/60",
                    highlighted === i && "bg-accent/60",
                  )}
                >
                  <Icon className="size-4 shrink-0" />
                  <span className="min-w-0 flex-1 truncate">{a.label}</span>
                  <Kbd>{a.key}</Kbd>
                </button>
              </div>
            ) : (
              <Tooltip key={a.id}>
                <TooltipTrigger
                  render={
                    <div
                      tabIndex={0}
                      aria-disabled="true"
                      className="flex h-8 w-full cursor-default items-center gap-2.5 rounded-(--control-radius) px-2.5 text-left text-sm opacity-50"
                    />
                  }
                >
                  <Icon className="size-4 shrink-0" />
                  <span className="min-w-0 flex-1 truncate">{a.label}</span>
                  <Kbd>{a.key}</Kbd>
                </TooltipTrigger>
                <TooltipPopup side="top">{SURFACE_NEEDS[a.id].hint}</TooltipPopup>
              </Tooltip>
            );
          })}
        </div>
        <p className="mt-4 text-center text-muted-foreground text-xs">
          Pick a machine to show it here: a thread's machine chip, or one under Machines in the sidebar.
        </p>
      </div>
    </div>
  );
}

function Empty({ children }: { children: ReactNode }) {
  return (
    <div className="flex min-h-0 flex-1 items-center justify-center px-5 text-center text-muted-foreground text-xs">
      {children}
    </div>
  );
}

function Loading() {
  return (
    <div className="p-4">
      <Rows n={3} />
    </div>
  );
}

/** The tabbed panel on the right (§15.2), about the selected machine. */
export function Inspector() {
  const inspector = useUi((s) => s.inspector);
  const inspect = useUi((s) => s.inspect);
  return (
    <div className="flex min-h-0 min-w-0 flex-1 flex-col">
      <div
        className="flex h-(--workspace-topbar-height) min-h-(--workspace-topbar-height) shrink-0 items-center gap-1 pr-3 pl-2"
        data-right-panel-tabbar
      >
        <ScrollArea radius="none" hideScrollbars scrollFade className="min-w-0 flex-1">
          <div role="tablist" aria-label="Panel tabs" className="flex h-full w-max min-w-full items-center gap-1">
            {INSPECTOR_TABS.map((t) => (
              <PanelTab key={t.id} tab={t} active={inspector.tab === t.id} onSelect={() => inspect(t.id)} />
            ))}
          </div>
        </ScrollArea>
        <RightPanelToggle />
      </div>
      <div className="flex min-h-0 flex-1 flex-col" data-right-panel-surface-content>
        {inspector.machine ? <MachinePane id={inspector.machine} tab={inspector.tab} /> : <RightPanelEmptyState />}
      </div>
    </div>
  );
}

function MachinePane({ id, tab }: { id: string; tab: InspectorTab }) {
  const machine = useQuery(machineQuery(id));
  // A failed poll keeps what was last read.
  if (!machine.data) return machine.isError ? <Empty>{machine.error.message}</Empty> : <Loading />;
  const m = machine.data;
  return (
    <Suspense fallback={<Loading />}>
      {tab === "machine" ? (
        <div className="min-h-0 flex-1 overflow-y-auto">
          <MachineTab machine={m} />
        </div>
      ) : tab === "diff" ? (
        <DiffPanel machine={m} />
      ) : tab === "files" ? (
        <FilesPanel machine={m} />
      ) : (
        <TerminalTab machine={m} />
      )}
    </Suspense>
  );
}

function MachineTab({ machine: m }: { machine: Machine }) {
  const projects = useQuery(projectsQuery);
  const org = projects.data?.find((p) => p.id === m.project)?.org_id;
  const members = useQuery({ ...membersQuery(org ?? ""), enabled: !!org });
  const names = new Map(members.data?.map((u) => [u.user_id, u.name]));
  return <MachineDetails machine={m} names={names} />;
}

function TerminalTab({ machine: m }: { machine: Machine }) {
  const act = useMachineAction();
  const thread = useUi((s) => s.thread);
  if (m.state !== "running")
    return (
      <Empty>
        <div className="space-y-3">
          <p>
            {m.name} is {m.state}.
          </p>
          {m.desired_state !== "running" && m.state !== "destroyed" && (
            <Button size="xs" variant="outline" onClick={() => act.mutate({ kind: "resume", machine: m })}>
              Resume
            </Button>
          )}
        </div>
      </Empty>
    );
  return <Terminal key={m.id} machine={m.id} thread={thread} />;
}
