// The right panel's tab strip and empty state follow T3 Code's RightPanelTabs
// and PanelLayoutControls (MIT; see THIRD_PARTY_NOTICES.md).
import { useQuery, useQueryClient } from "@tanstack/react-query";
import {
  ChevronLeft,
  ChevronRight,
  FileDiff,
  FileIcon,
  Files,
  GitPullRequestArrow,
  Globe2,
  Hexagon,
  Link2,
  Maximize2,
  MessagesSquare,
  Minimize2,
  NotebookPen,
  PanelRightIcon,
  Plus,
  type LucideIcon,
  TerminalSquare,
} from "lucide-react";
import {
  type DragEvent as ReactDragEvent,
  type KeyboardEvent as ReactKeyboardEvent,
  lazy,
  type MouseEvent as ReactMouseEvent,
  type ReactNode,
  Suspense,
  useEffect,
  useEffectEvent,
  useRef,
  useState,
} from "react";
import { useMachineAction } from "@/api/machines";
import { threadPullRequestsQuery } from "@/api/pull-requests";
import { entriesQuery, machineQuery, machinesQuery, membersQuery, projectsQuery, threadQuery } from "@/api/queries";
import type { Machine } from "@/api/types";
import { matches, shortcutLabel } from "@/lib/keybindings";
import { draftKey, isDirty, useFileDrafts } from "@/lib/file-drafts";
import { useShownMachine } from "@/lib/shown-machine";
import { type InspectorTab, type PanelTab, useUi } from "@/lib/store";
import { useTerminalName } from "@/lib/terminals";
import { cn } from "@/lib/utils";
import { MachineDetails } from "./machine";
import { NotesPane, useNotesProject } from "./notes";
import { notify } from "./notices";
import { closeSideChat, SideChatPane, SideChatTabIcon, sideChatDisabledReason, useSideChatTab, useStartSideChat } from "./side-chat";
import { Button } from "./ui/button";
import { Kbd } from "./ui/kbd";
import { Menu, MenuItem, MenuPopup, MenuShortcut, MenuTrigger } from "./ui/menu";
import { PanelTabCloseButton } from "./ui/panel-tab-close-button";
import { ScrollArea } from "./ui/scroll-area";
import { Rows } from "./ui/skeleton";
import { Toggle } from "./ui/toggle";
import { Tooltip, TooltipPopup, TooltipTrigger } from "./ui/tooltip";

// xterm.js and Pierre's views are most of the bundle: load them when their tab opens.
const Terminal = lazy(() => import("./terminal").then((m) => ({ default: m.Terminal })));
const DiffPanel = lazy(() => import("./diff-panel").then((m) => ({ default: m.DiffPanel })));
const FilesPanel = lazy(() => import("./files-panel").then((m) => ({ default: m.FilesPanel })));
const BrowserPanel = lazy(() => import("./browser-panel").then((m) => ({ default: m.BrowserPanel })));
const FileEntryIcon = lazy(() => import("./pierre").then((m) => ({ default: m.FileEntryIcon })));
const PullRequestPanel = lazy(() => import("./pull-requests/pull-request-panel").then((m) => ({ default: m.PullRequestPanel })));
const ThreadPullRequestsPanel = lazy(() =>
  import("./pull-requests/thread-pull-requests").then((m) => ({ default: m.ThreadPullRequestsPanel })),
);

const mac = typeof navigator !== "undefined" && /Mac|iPhone|iPad/.test(navigator.platform);
const MOD = mac ? "⌘" : "Ctrl+";
const ALT = mac ? "⌥" : "Alt+";
const SHIFT = mac ? "⇧" : "Shift+";

export const INSPECTOR_TABS: { id: InspectorTab; label: string; icon: LucideIcon; key: string; shortcut?: string }[] = [
  { id: "diff", label: "Diff", icon: FileDiff, key: "D", shortcut: `${MOD}D` },
  { id: "files", label: "Files", icon: Files, key: "F" },
  { id: "term", label: "Terminal", icon: TerminalSquare, key: "T" },
  { id: "browser", label: "Browser", icon: Globe2, key: "B", shortcut: shortcutLabel("preview.toggle") },
  { id: "machine", label: "Machine", icon: Hexagon, key: "M" },
];

// T3 Code's mod+T, mod+W and mod+Shift+T are the browser's in a tab; these take Alt as well.
export const NEW_TAB_SHORTCUT = `${MOD}${ALT}T`;
export const CLOSE_TAB_SHORTCUT = `${MOD}${ALT}W`;
export const REOPEN_TAB_SHORTCUT = `${MOD}${ALT}${SHIFT}T`;

/** Typing in a field, the composer or a terminal keeps its keys. */
export function typingIn(target: EventTarget | null): boolean {
  return (
    target instanceof Element &&
    target.closest('input, textarea, select, [contenteditable]:not([contenteditable="false"])') !== null
  );
}

/**
 * The panel's shortcuts, on the window: mod+D toggles the diff (hiding the
 * panel when it already shows it), mod+Alt+B shows or hides the panel,
 * mod+Alt+W closes the tab shown and mod+Alt+Shift+T reopens the one closed
 * last. Mounted by the shell, so they work with the panel closed. (mod+J is
 * the terminal drawer's, as T3 Code's is.)
 */
export function useInspectorShortcuts() {
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.isComposing) return;
      if (typingIn(e.composedPath()[0] ?? e.target)) return;
      const ui = useUi.getState();
      if (matches("rightPanel.toggle", e)) ui.togglePanel();
      else if (matches("diff.toggle", e)) ui.toggleTab("diff");
      else if (matches("preview.toggle", e)) ui.toggleTab("browser");
      else if (matches("notes.toggle", e)) ui.toggleNotes();
      else if (matches("view.close", e) && ui.panel.open && ui.inspector.tab) {
        if (!e.repeat) ui.closeTab(ui.inspector.tab);
      } else if (matches("view.reopenClosed", e) && ui.closed.length > 0) {
        if (!e.repeat) ui.reopenClosedTab();
      } else return;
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
      <TooltipPopup side="bottom">Toggle right panel ({shortcutLabel("rightPanel.toggle")})</TooltipPopup>
    </Tooltip>
  );
}

/** The way back to a closed panel, for page headers (the panel's own toggle goes with it). */
export function RightPanelReopen({ className }: { className?: string }) {
  const open = useUi((s) => s.panel.open);
  return open ? null : <RightPanelToggle className={className} />;
}

/** Maximizes the panel over the chat, or restores its width (T3 Code's RightPanelMaximizeControl). */
function RightPanelMaximizeControl() {
  const maximized = useUi((s) => !!s.panel.maximized);
  const setMaximized = useUi((s) => s.setMaximized);
  const label = maximized ? "Restore panel size" : "Maximize panel";
  return (
    <Tooltip>
      <TooltipTrigger
        render={
          <Toggle className="shrink-0" pressed={maximized} onPressedChange={() => setMaximized(!maximized)} aria-label={label} variant="ghost" size="sm">
            {maximized ? <Minimize2 className="size-4" /> : <Maximize2 className="size-4" />}
          </Toggle>
        }
      />
      <TooltipPopup side="bottom">{label}</TooltipPopup>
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
  browser: { fits: (m) => m.state === "running", hint: "Available when a machine is running." },
  machine: { fits: () => true, hint: "Available when the thread has a machine." },
};

/**
 * The tabs you can open: each on the machine shown when it fits, else the
 * first of the thread's that does; and in a thread, a new side chat (T3 Code's).
 */
function useSurfaceActions() {
  const inspect = useUi((s) => s.inspect);
  const thread = useUi((s) => s.thread);
  const machines = useQuery({ ...machinesQuery({ thread: thread ?? "" }), enabled: !!thread });
  const { shown } = useShownMachine();
  const detail = useQuery({ ...threadQuery(thread ?? ""), enabled: !!thread });
  const entries = useQuery({ ...entriesQuery(thread ?? ""), enabled: !!thread });
  const side = useStartSideChat(thread);
  const qc = useQueryClient();
  const live = [shown.data, ...(machines.data ?? [])].filter((m): m is Machine => !!m && m.state !== "destroyed");
  const project = useNotesProject();
  const actions: { id: InspectorTab | "side" | "pr" | "prs" | "notes"; label: string; icon: LucideIcon; key: string; shortcut?: string; available: boolean; hint: string; open(): void }[] = [
    ...INSPECTOR_TABS.map((t) => {
      const m = live.find(SURFACE_NEEDS[t.id].fits);
      return { ...t, available: !!m, hint: SURFACE_NEEDS[t.id].hint, open: () => inspect(t.id, m?.id) };
    }),
    {
      id: "notes",
      label: "Notes",
      icon: NotebookPen,
      key: "N",
      shortcut: shortcutLabel("notes.toggle"),
      available: !!project,
      hint: "Open a project to see its notes",
      open: () => useUi.getState().toggleNotes(),
    },
  ];
  if (!thread) return actions;
  const reason = sideChatDisabledReason(detail.data, (entries.data?.entries.length ?? 0) > 0);
  // The Pull request tab opens the thread's newest; with none, the list says how to link one.
  const openPullRequest = () =>
    void qc.fetchQuery(threadPullRequestsQuery(thread)).then(
      (l) => {
        const pr = l.pull_requests[0];
        if (pr) useUi.getState().inspectPullRequest(pr.repo, pr.number);
        else useUi.getState().inspectPullRequests();
      },
      () => useUi.getState().inspectPullRequests(),
    );
  return [
    ...actions,
    { id: "pr", label: "Pull request", icon: GitPullRequestArrow, key: "P", available: true, hint: "", open: openPullRequest },
    {
      id: "prs",
      label: "Linked pull requests",
      icon: Link2,
      key: "L",
      available: true,
      hint: "",
      open: () => useUi.getState().inspectPullRequests(),
    },
    {
      id: "side",
      label: "Side chat",
      icon: MessagesSquare,
      key: "S",
      available: !reason && !side.pending,
      hint: reason ?? "Starting a side chat",
      open: () => void side.start().catch((e: Error) => notify(`Starting a side chat: ${e.message}`)),
    },
  ];
}

type SurfaceAction = ReturnType<typeof useSurfaceActions>[number];

function surfaceForKey(actions: SurfaceAction[], e: Pick<KeyboardEvent, "key" | "metaKey" | "ctrlKey" | "altKey" | "defaultPrevented" | "isComposing">) {
  if (e.defaultPrevented || e.isComposing || e.metaKey || e.ctrlKey || e.altKey) return undefined;
  return actions.find((a) => a.available && a.key.toLowerCase() === e.key.toLowerCase());
}

/** A tab's title, icon and shortcut: a file's is its name and the file tree's icon for it. */
function tabLabel(tab: PanelTab): { title: string; icon: ReactNode; shortcut?: string } {
  if (tab.kind === "side") return { title: "Side chat", icon: <MessagesSquare className="size-3 shrink-0" /> };
  if (tab.kind === "prs") return { title: "Linked pull requests", icon: <Link2 className="size-3 shrink-0" /> };
  if (tab.kind === "notes") return { title: "Notes", icon: <NotebookPen className="size-3 shrink-0" />, shortcut: shortcutLabel("notes.toggle") };
  if (tab.kind === "pr") return { title: `#${tab.number}`, icon: <GitPullRequestArrow className="size-3 shrink-0" /> };
  if (tab.kind === "file")
    return {
      title: tab.path.slice(tab.path.lastIndexOf("/") + 1),
      icon: (
        <Suspense fallback={<FileIcon className="size-3 shrink-0" />}>
          <FileEntryIcon path={tab.path} className="size-3" />
        </Suspense>
      ),
    };
  const { label, icon: Icon, shortcut } = INSPECTOR_TABS.find((t) => t.id === tab.kind)!;
  return { title: label, icon: <Icon className="size-3 shrink-0" />, shortcut };
}

function PanelTabView(props: {
  tab: PanelTab;
  active: boolean;
  onActivate: () => void;
  onClose: () => void;
  onContextMenu: (e: ReactMouseEvent) => void;
  onDragStart: () => void;
  onDragOver: (e: ReactDragEvent<HTMLDivElement>) => void;
  onDragEnd: () => void;
}) {
  const label = tabLabel(props.tab);
  const { shortcut } = label;
  // The terminal's is the one you're in's name: what runs in it (T3 Code's RightPanelTabs).
  const thread = useUi((s) => s.thread);
  const machine = useUi((s) => (props.tab.kind === "term" ? s.inspector.machine : undefined));
  const terminal = useTerminalName(thread, machine, undefined, true);
  // A side chat's is its title, and its icon says whether it works or needs you.
  const side = useSideChatTab(props.tab.kind === "side" ? props.tab.thread : undefined);
  const title = props.tab.kind === "side" ? side.title || label.title : (terminal ?? label.title);
  const icon = props.tab.kind === "side" ? <SideChatTabIcon state={side.state} /> : label.icon;
  // T3 Code's pending marker: the file has edits not saved yet.
  const unsaved = useFileDrafts((s) => props.tab.kind === "file" && isDirty(s.drafts[draftKey(props.tab.machine, props.tab.path)]));
  return (
    <div
      data-active-tab={props.active}
      data-tab-id={props.tab.id}
      draggable
      onDragStart={(e) => {
        e.dataTransfer?.setData("text/plain", props.tab.id);
        if (e.dataTransfer) e.dataTransfer.effectAllowed = "move";
        props.onDragStart();
      }}
      onDragOver={props.onDragOver}
      onDrop={(e) => e.preventDefault()}
      onDragEnd={props.onDragEnd}
      // A middle click closes the tab, not autoscroll.
      onMouseDown={(e) => e.button === 1 && e.preventDefault()}
      onAuxClick={(e) => {
        if (e.button !== 1) return;
        e.preventDefault();
        e.stopPropagation();
        props.onClose();
      }}
      onContextMenu={props.onContextMenu}
      className={cn(
        "group/tab flex h-6 max-md:h-11 max-w-36 max-md:max-w-52 shrink-0 cursor-pointer items-center gap-0.5 rounded-md pr-2 max-md:pr-0 pl-1.5 text-xs",
        props.active ? "bg-accent text-foreground" : "text-muted-foreground hover:bg-accent/60 hover:text-foreground",
      )}
    >
      <PanelTabCloseButton label={`Close ${title}`} onClick={props.onClose}>
        {icon}
        {unsaved && <span data-testid="unsaved" className="absolute -right-0.5 -bottom-0.5 size-1.5 rounded-full bg-current" aria-hidden />}
      </PanelTabCloseButton>
      <Tooltip>
        <TooltipTrigger
          render={
            <button
              type="button"
              role="tab"
              aria-label={props.tab.kind === "side" && side.state ? `${title}, ${side.state}` : undefined}
              aria-selected={props.active}
              onClick={props.onActivate}
              className="flex min-w-0 max-md:min-h-11 cursor-pointer items-center gap-1.5 rounded-sm outline-none focus-visible:ring-2 focus-visible:ring-ring"
            />
          }
        >
          <span className="hidden max-md:flex" aria-hidden>{icon}</span>
          <span className="truncate">{title}</span>
          {unsaved && <span className="sr-only">, unsaved</span>}
        </TooltipTrigger>
        <TooltipPopup>
          {title}
          {unsaved ? " (unsaved)" : ""}
          {shortcut ? ` (${shortcut})` : ""}
        </TooltipPopup>
      </Tooltip>
    </div>
  );
}

function SurfaceMenuItem({ action }: { action: SurfaceAction }) {
  const Icon = action.icon;
  const item = (
    <MenuItem
      className={action.available ? undefined : "data-disabled:pointer-events-auto"}
      onClick={action.open}
      disabled={!action.available}
      aria-keyshortcuts={action.key}
    >
      <Icon />
      {action.label}
      <MenuShortcut>{action.key}</MenuShortcut>
    </MenuItem>
  );
  if (action.available) return item;
  return (
    <Tooltip>
      <TooltipTrigger render={item} />
      <TooltipPopup side="top">{action.hint}</TooltipPopup>
    </Tooltip>
  );
}

type TabMenu = { id: string; x: number; y: number };

/** The tabs you opened, in your order, and the "+" menu that opens more (T3 Code's RightPanelTabs). */
function PanelTabs() {
  const tabs = useUi((s) => s.tabs);
  const active = useUi((s) => s.inspector.tab);
  const ui = useUi.getState();
  const qc = useQueryClient();
  const actions = useSurfaceActions();
  const addRef = useRef<HTMLButtonElement>(null);
  const [adding, setAdding] = useState(false);
  const [menu, setMenu] = useState<TabMenu | null>(null);
  const [menuOpen, setMenuOpen] = useState(false);
  const dragging = useRef<string | null>(null);

  const onNewTabKey = useEffectEvent((e: KeyboardEvent) => {
    if (e.defaultPrevented || e.isComposing || !(e.metaKey || e.ctrlKey) || !e.altKey || e.shiftKey || e.code !== "KeyT") return;
    if (typingIn(e.composedPath()[0] ?? e.target)) return;
    if (!adding && document.querySelector(SHORTCUT_BLOCKING_LAYERS)) return;
    e.preventDefault();
    e.stopPropagation();
    if (e.repeat) return;
    addRef.current?.focus();
    setAdding(true);
  });
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => onNewTabKey(e);
    document.addEventListener("keydown", onKey, true);
    return () => document.removeEventListener("keydown", onKey, true);
  }, []);

  const onAddMenuKey = (e: ReactKeyboardEvent<HTMLDivElement>) => {
    const a = surfaceForKey(actions, e.nativeEvent);
    if (!a) return;
    e.preventDefault();
    e.stopPropagation();
    setAdding(false);
    a.open();
  };

  const index = menu ? tabs.findIndex((t) => t.id === menu.id) : -1;
  const menuTab = tabs[index] as PanelTab | undefined;
  const anchor = menu && {
    getBoundingClientRect: () => ({ x: menu.x, y: menu.y, left: menu.x, top: menu.y, right: menu.x, bottom: menu.y, width: 0, height: 0, toJSON: () => ({}) }),
  };
  const run = (fn: () => void) => () => {
    setMenuOpen(false);
    fn();
  };

  return (
    <div className="flex h-full w-max min-w-full items-center gap-1">
      <div role="tablist" aria-label="Panel tabs" className="flex h-full items-center gap-1">
        {tabs.map((t, i) => (
          <PanelTabView
            key={t.id}
            tab={t}
            active={t.id === active}
            onActivate={() => ui.activateTab(t.id)}
            onClose={() => (t.kind === "side" ? closeSideChat(qc, t.thread) : ui.closeTab(t.id))}
            onContextMenu={(e) => {
              e.preventDefault();
              e.stopPropagation();
              setMenu({ id: t.id, x: e.clientX, y: e.clientY });
              setMenuOpen(true);
            }}
            onDragStart={() => (dragging.current = t.id)}
            onDragEnd={() => (dragging.current = null)}
            onDragOver={(e) => {
              const from = dragging.current === null ? -1 : tabs.findIndex((x) => x.id === dragging.current);
              if (from < 0) return;
              e.preventDefault();
              if (from === i) return;
              // Past the middle of the tab it's dragged over, in the way it's going, it takes that place.
              const r = e.currentTarget.getBoundingClientRect();
              const past = e.clientX > r.left + r.width / 2;
              if (from < i ? past : !past) ui.moveTab(dragging.current!, i);
            }}
          />
        ))}
      </div>
      <Menu open={adding} onOpenChange={setAdding}>
        <MenuTrigger
          ref={addRef}
          render={<Button aria-label="Add panel surface" aria-keyshortcuts={NEW_TAB_SHORTCUT} className="shrink-0" size="icon-xs" variant="ghost-muted" />}
        >
          <Plus className="size-3.5" />
        </MenuTrigger>
        <MenuPopup align="start" side="bottom" sideOffset={6} onKeyDownCapture={onAddMenuKey}>
          {actions.map((a) => (
            <SurfaceMenuItem key={a.id} action={a} />
          ))}
        </MenuPopup>
      </Menu>
      <Menu open={menuOpen && !!menu} onOpenChange={setMenuOpen}>
        <MenuPopup anchor={anchor ?? undefined} align="start" side="bottom" sideOffset={2}>
          {menu && (
            <>
              {menuTab?.kind === "file" && (
                <MenuItem onClick={run(() => void navigator.clipboard?.writeText(menuTab.path))}>Copy path</MenuItem>
              )}
              <MenuItem onClick={run(() => ui.closeTab(menu.id))}>Close</MenuItem>
              <MenuItem disabled={tabs.length <= 1} onClick={run(() => ui.closeOtherTabs(menu.id))}>
                Close others
              </MenuItem>
              <MenuItem disabled={index < 0 || index >= tabs.length - 1} onClick={run(() => ui.closeTabsToRight(menu.id))}>
                Close to the right
              </MenuItem>
              <MenuItem disabled={tabs.length === 0} onClick={run(() => ui.closeAllTabs())}>
                Close all
              </MenuItem>
            </>
          )}
        </MenuPopup>
      </Menu>
    </div>
  );
}

const TAB_SCROLL_EDGE_TOLERANCE = 1;

const tabViewport = (root: HTMLDivElement | null) => root?.querySelector<HTMLDivElement>('[data-slot="scroll-area-viewport"]') ?? null;

/**
 * The tabs, scrolled sideways when they overflow: by the wheel, by the
 * arrows that show then, and to the tab shown (T3 Code's RightPanelTabs).
 */
function TabStrip() {
  const active = useUi((s) => s.inspector.tab);
  const ref = useRef<HTMLDivElement>(null);
  const [scroll, setScroll] = useState({ hasOverflow: false, canScrollLeft: false, canScrollRight: false });

  const measure = useEffectEvent(() => {
    const v = tabViewport(ref.current);
    if (!v) return;
    const hasOverflow = v.scrollWidth - v.clientWidth > TAB_SCROLL_EDGE_TOLERANCE;
    const canScrollLeft = hasOverflow && v.scrollLeft > TAB_SCROLL_EDGE_TOLERANCE;
    const canScrollRight = hasOverflow && v.scrollLeft + v.clientWidth < v.scrollWidth - TAB_SCROLL_EDGE_TOLERANCE;
    setScroll((c) =>
      c.hasOverflow === hasOverflow && c.canScrollLeft === canScrollLeft && c.canScrollRight === canScrollRight
        ? c
        : { hasOverflow, canScrollLeft, canScrollRight },
    );
  });

  const scrollTabs = (direction: -1 | 1) => {
    const v = tabViewport(ref.current);
    if (!v) return;
    const reduceMotion = window.matchMedia?.("(prefers-reduced-motion: reduce)").matches;
    v.scrollBy({ left: direction * Math.max(120, v.clientWidth * 0.75), behavior: reduceMotion ? "auto" : "smooth" });
  };

  useEffect(() => {
    if (!active || !scroll.hasOverflow) return;
    ref.current?.querySelector<HTMLElement>("[data-active-tab='true']")?.scrollIntoView?.({ block: "nearest", inline: "nearest" });
  }, [active, scroll.hasOverflow]);

  useEffect(() => {
    const v = tabViewport(ref.current);
    if (!v) return;
    const onChange = () => measure();
    const resize = typeof ResizeObserver === "undefined" ? undefined : new ResizeObserver(onChange);
    resize?.observe(v);
    if (v.firstElementChild) resize?.observe(v.firstElementChild);
    v.addEventListener("scroll", onChange, { passive: true });
    measure();
    // A vertical wheel scrolls the tabs sideways, unless it's a pinch.
    const onWheel = (e: WheelEvent) => {
      if (e.ctrlKey) return;
      let delta = Math.abs(e.deltaX) > Math.abs(e.deltaY) ? e.deltaX : e.deltaY;
      if (e.deltaMode === WheelEvent.DOM_DELTA_LINE) delta *= 16;
      if (e.deltaMode === WheelEvent.DOM_DELTA_PAGE) delta *= v.clientWidth;
      if (delta === 0) return;
      const before = v.scrollLeft;
      v.scrollLeft += delta;
      if (v.scrollLeft === before) return;
      e.preventDefault();
      measure();
    };
    v.addEventListener("wheel", onWheel, { passive: false });
    return () => {
      resize?.disconnect();
      v.removeEventListener("scroll", onChange);
      v.removeEventListener("wheel", onWheel);
    };
  }, []);

  return (
    <>
      <ScrollArea ref={ref} radius="none" hideScrollbars scrollFade className="min-w-0 flex-1" data-right-panel-tab-list>
        <PanelTabs />
      </ScrollArea>
      {scroll.hasOverflow && (
        <div className="flex shrink-0 items-center gap-0.5" role="group" aria-label="Scroll panel tabs">
          {([-1, 1] as const).map((d) => {
            const label = d < 0 ? "Scroll tabs left" : "Scroll tabs right";
            return (
              <Tooltip key={d}>
                <TooltipTrigger
                  render={
                    <span className="inline-flex">
                      <Button
                        aria-label={label}
                        disabled={d < 0 ? !scroll.canScrollLeft : !scroll.canScrollRight}
                        onClick={() => scrollTabs(d)}
                        size="icon-xs"
                        variant="ghost"
                      >
                        {d < 0 ? <ChevronLeft /> : <ChevronRight />}
                      </Button>
                    </span>
                  }
                />
                <TooltipPopup>{label}</TooltipPopup>
              </Tooltip>
            );
          })}
        </div>
      )}
    </>
  );
}

// Module-level, so React runs it on mount and unmount only; the composer keeps a caret it has.
function focusOnMount(node: HTMLDivElement | null) {
  if (node && !typingIn(document.activeElement)) node.focus();
}

/**
 * T3 Code's "Open a surface": the tabs, by letter, while none is open (or
 * no machine is picked); each opens on the machine shown or the first of
 * the thread's it can show, and is greyed out, saying why, while none.
 */
function RightPanelEmptyState() {
  const tab = useUi((s) => s.inspector.tab);
  const actions = useSurfaceActions();
  const available = actions.filter((a) => a.available);
  const [highlight, setHighlight] = useState(-1);
  const highlighted = available.length === 0 ? -1 : Math.min(highlight, available.length - 1);
  const shortcut = useEffectEvent((e: KeyboardEvent) => {
    const a = surfaceForKey(available, e);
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
                    "flex h-8 max-md:h-11 w-full cursor-pointer items-center gap-2.5 rounded-(--control-radius) px-2.5 text-left text-sm transition-colors group-hover:bg-accent/60",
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
                      className="flex h-8 max-md:h-11 w-full cursor-default items-center gap-2.5 rounded-(--control-radius) px-2.5 text-left text-sm opacity-50"
                    />
                  }
                >
                  <Icon className="size-4 shrink-0" />
                  <span className="min-w-0 flex-1 truncate">{a.label}</span>
                  <Kbd>{a.key}</Kbd>
                </TooltipTrigger>
                <TooltipPopup side="top">{a.hint}</TooltipPopup>
              </Tooltip>
            );
          })}
        </div>
        <p className="mt-4 text-center text-muted-foreground text-xs">
          Pick a machine from the thread's machine picker or under Machines in the sidebar.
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

/** The tabbed panel on the right (§15.2), about the selected machine; in a sheet (a narrow screen), it can't be maximized. */
export function Inspector({ sheet = false }: { sheet?: boolean }) {
  const inspector = useUi((s) => s.inspector);
  const shown = useUi((s) => s.tabs.find((t) => t.id === s.inspector.tab));
  return (
    <div className="flex min-h-0 min-w-0 flex-1 flex-col">
      <div
        className="flex h-(--workspace-topbar-height) min-h-(--workspace-topbar-height) shrink-0 items-center gap-1 pr-3 pl-2"
        data-right-panel-tabbar
      >
        <TabStrip />
        {!sheet && <RightPanelMaximizeControl />}
        <RightPanelToggle />
      </div>
      <div className="flex min-h-0 flex-1 flex-col" data-right-panel-surface-content>
        {shown?.kind === "side" ? (
          <SideChatPane key={shown.thread} thread={shown.thread} />
        ) : shown?.kind === "pr" || shown?.kind === "prs" ? (
          <PullRequestsPane tab={shown} />
        ) : shown?.kind === "notes" ? (
          <NotesPane />
        ) : shown && (shown.kind === "file" || inspector.machine) ? (
          <MachinePane id={shown.kind === "file" ? shown.machine : inspector.machine!} tab={shown} />
        ) : (
          <RightPanelEmptyState />
        )}
      </div>
    </div>
  );
}

/** The Pull request tabs, about the thread on screen. */
function PullRequestsPane({ tab }: { tab: Extract<PanelTab, { kind: "pr" | "prs" }> }) {
  const thread = useUi((s) => s.thread);
  if (!thread) return <Empty>Open a thread to see its pull requests.</Empty>;
  return (
    <Suspense fallback={<Loading />}>
      {tab.kind === "pr" ? (
        <PullRequestPanel key={tab.id} thread={thread} repo={tab.repo} number={tab.number} />
      ) : (
        <ThreadPullRequestsPanel thread={thread} />
      )}
    </Suspense>
  );
}

function MachinePane({ id, tab }: { id: string; tab: PanelTab }) {
  const machine = useQuery(machineQuery(id));
  // A failed poll keeps what was last read.
  if (!machine.data) return machine.isError ? <Empty>{machine.error.message}</Empty> : <Loading />;
  const m = machine.data;
  return (
    <Suspense fallback={<Loading />}>
      {tab.kind === "machine" ? (
        <div className="min-h-0 flex-1 overflow-y-auto">
          <MachineTab machine={m} />
        </div>
      ) : tab.kind === "diff" ? (
        <DiffPanel machine={m} />
      ) : tab.kind === "file" ? (
        <FilesPanel key={tab.id} machine={m} path={tab.path} tab={tab.id} />
      ) : tab.kind === "files" ? (
        <FilesPanel key={tab.id} machine={m} />
      ) : tab.kind === "browser" ? (
        <BrowserTab machine={m} />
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

/** A machine that isn't running: what it is, and resuming it. */
function NotRunning({ machine: m }: { machine: Machine }) {
  const act = useMachineAction();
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
}

function BrowserTab({ machine: m }: { machine: Machine }) {
  if (m.state !== "running") return <NotRunning machine={m} />;
  return <BrowserPanel key={m.id} machine={m} />;
}

function TerminalTab({ machine: m }: { machine: Machine }) {
  const thread = useUi((s) => s.thread);
  if (m.state !== "running") return <NotRunning machine={m} />;
  return <Terminal key={m.id} machine={m.id} thread={thread} panel />;
}
