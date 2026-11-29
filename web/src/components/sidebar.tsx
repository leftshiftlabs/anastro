import {
  DndContext,
  type DragEndEvent,
  type DragMoveEvent,
  DragOverlay,
  type DragStartEvent,
  MeasuringStrategy,
  type Modifier,
  PointerSensor,
  useSensor,
  useSensors,
} from "@dnd-kit/core";
import { restrictToFirstScrollableAncestor, restrictToVerticalAxis } from "@dnd-kit/modifiers";
import { type AnimateLayoutChanges, defaultAnimateLayoutChanges, SortableContext, type SortingStrategy, useSortable, verticalListSortingStrategy } from "@dnd-kit/sortable";
import { CSS } from "@dnd-kit/utilities";
import { useMutation, useQueries, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate, useParams } from "@tanstack/react-router";
import { useAssistantBadge } from "@/routes/assistant";
import {
  BotIcon,
  AlarmClockIcon,
  AlarmClockOffIcon,
  CheckIcon,
  ChevronDownIcon,
  ChevronRightIcon,
  CircleAlertIcon,
  CircleCheckIcon,
  CircleDashedIcon,
  CircleDotDashedIcon,
  ClockIcon,
  EllipsisIcon,
  FolderIcon,
  FolderPenIcon,
  HexagonIcon,
  LogOutIcon,
  MessageCircleQuestionIcon,
  MoonIcon,
  PanelLeftCloseIcon,
  PencilIcon,
  PinIcon,
  PinOffIcon,
  PlusIcon,
  SearchIcon,
  ServerIcon,
  Settings2Icon,
  SquareKanbanIcon,
  SettingsIcon,
  ShieldQuestionIcon,
  SquarePenIcon,
  SunIcon,
  Trash2Icon,
  Undo2Icon,
  XIcon,
} from "lucide-react";
import { type CSSProperties, type ReactNode, useEffect, useMemo, useRef, useState } from "react";
import { api, call, errorMessage } from "@/api/client";
import { boardsQuery, machinesQuery, threadQuery, threadsQuery, whoamiQuery } from "@/api/queries";
import type { Project, Thread, ThreadMatch } from "@/api/types";
import { MENTION_TYPE } from "@/lib/chat-context";
import { collisionDetection, type DropSection, dropTarget, type DropVerb, dropVerb, itemId, listItems, type Marker, markerId, planDrop } from "@/lib/sidebar-drag";
import { threadMention, threadUrl } from "@/lib/composer-menu";
import { desktop } from "@/lib/desktop";
import { clearSensitiveAccountState } from "@/lib/account-storage";
import { useDrafts } from "@/lib/drafts";
import { findOccurrences, requestFind } from "@/lib/find";
import { useCompact, useNavDrawer } from "@/lib/compact";
import { slug } from "@/lib/format";
import { useCurrent, useSidebarProject } from "@/lib/org";
import { matches, shortcutLabel } from "@/lib/keybindings";
import { updateSettings } from "@/lib/settings";
import { mod } from "@/lib/shortcuts";
import { workspaceArea } from "@/lib/workspace-focus";
import { MIN_MAIN, MIN_SIDEBAR, type Shelf, useUi } from "@/lib/store";
import {
  bulkActionItems,
  cached,
  clearSelection,
  offerUndo,
  patchThread,
  pick,
  threadActionItems,
  undoLatest,
  undoSummary,
  useThreadSelection,
  useThreadUndo,
} from "@/lib/thread-actions";
import {
  type RowStatus,
  rowStatus,
  rowTime,
  SETTLED_INITIAL,
  SETTLED_PAGE,
  type Section,
  shelve,
  shortAgo,
  snoozePresets,
  wakeLabel,
} from "@/lib/thread-list";
import { sidebarMachines } from "@/lib/machine-list";
import { cn } from "@/lib/utils";
import { openCommandPalette } from "./command-palette";
import { openAddProject } from "./add-project";
import { openNewBoard } from "./new-board";
import { requestCustomSnooze } from "./custom-snooze";
import { ConfirmDialog } from "./confirm";
import { notify } from "./notices";
import { MachineDot } from "./state";
import { ThreadMenuItems, useThreadActions } from "./thread-menu";
import { Button } from "./ui/button";
import { openNewOrg } from "./new-org";
import {
  Menu,
  MenuGroup,
  MenuGroupLabel,
  MenuItem,
  MenuItemDetail,
  MenuPopup,
  MenuRadioGroup,
  MenuRadioItem,
  MenuRadioItemIndicator,
  MenuSeparator,
  MenuTrigger,
} from "./ui/menu";
import { Rows } from "./ui/skeleton";
import { Tooltip, TooltipPopup, TooltipTrigger } from "./ui/tooltip";
import { Mark } from "@/components/mark";

const row =
  "flex w-full cursor-pointer items-center gap-2.5 rounded-(--control-radius) px-2.5 text-left outline-none hover:bg-sidebar-row-hover focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring";

/** The widest the sidebar may be: room for the chat beside it (T3 Code's threadSidebarWidth.ts). */
const maxWidth = () => Math.max(MIN_SIDEBAR, window.innerWidth - MIN_MAIN);

/** Projects, threads and machines on the left (§15.2), in T3 Code's sidebar. */
export function Sidebar({ drawer = false }: { drawer?: boolean }) {
  const { org, projects, oneOffProject } = useCurrent();
  const project = useSidebarProject();
  const navigate = useNavigate();
  const width = useUi((s) => s.sidebar.width);
  const setSidebar = useUi((s) => s.setSidebar);
  const [query, setQuery] = useState("");
  const search = useRef<HTMLInputElement>(null);

  // A new thread: in the one project, else pick where in the palette (T3 Code's chat.new).
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.repeat || !matches("chat.new", e)) return;
      if (e.target instanceof Element && e.target.closest("[data-terminal-id], [data-command-palette]")) return;
      e.preventDefault();
      e.stopPropagation();
      if (projects.length === 0 || project?.one_off_for) void navigate({ to: "/one-off" });
      else if (projects.length > 1) openCommandPalette("action:new-thread-in");
      else void navigate({ to: "/projects/$projectId", params: { projectId: projects[0].id } });
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [projects, project, navigate]);

  return (
    <aside
      className={cn("relative flex h-full shrink-0 flex-col bg-sidebar text-sidebar-foreground", !drawer && "border-r")}
      style={drawer ? undefined : { width: Math.min(width, maxWidth()) }}
      aria-label="Navigation"
      {...workspaceArea("sidebar", 0)}
    >
      <div className="flex h-(--workspace-topbar-height) shrink-0 items-center gap-2 px-3">
        <Link
          to="/"
          aria-label="Home"
          className="ml-1 flex h-7 shrink-0 items-center rounded-(--control-radius) outline-none hover:bg-sidebar-row-hover focus-visible:ring-2 focus-visible:ring-ring max-md:h-11"
        >
          <Mark />
        </Link>
        <OrgMenu />
        <ThemeToggle />
        <Tooltip>
          <TooltipTrigger render={
              <Button
                variant="ghost"
                size="icon-xs"
                aria-label="Hide the sidebar"
                onClick={() => (drawer ? useNavDrawer.getState().setOpen(false) : setSidebar({ open: false }))}
              />
            }>
            <PanelLeftCloseIcon />
          </TooltipTrigger>
          <TooltipPopup>Hide the sidebar ({shortcutLabel("sidebar.toggle")})</TooltipPopup>
        </Tooltip>
        {project && (
          <Tooltip>
            <TooltipTrigger
              render={
                <Button
                  variant="ghost"
                  size="icon-xs"
                  aria-label="New thread"
                  onClick={() => void navigate({ to: "/projects/$projectId", params: { projectId: project.id } })}
                />
              }
            >
              <SquarePenIcon />
            </TooltipTrigger>
            <TooltipPopup>New thread ({shortcutLabel("chat.new")})</TooltipPopup>
          </Tooltip>
        )}
      </div>
      {project && (
        <div className="px-2 pb-1">
          <div className="flex h-8 max-md:h-11 items-center gap-2 rounded-md px-2 text-sm text-sidebar-muted-foreground focus-within:bg-sidebar-row-hover focus-within:text-sidebar-foreground focus-within:ring-1 focus-within:ring-inset focus-within:ring-ring/70 hover:bg-sidebar-row-hover">
            <SearchIcon className="size-4 shrink-0" />
            <input
              ref={search}
              type="search"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              onKeyDown={(e) => e.key === "Escape" && setQuery("")}
              placeholder="Search"
              aria-label="Search threads"
              className="min-w-0 max-md:h-11 max-md:text-base flex-1 bg-transparent text-foreground outline-none placeholder:text-sidebar-muted-foreground [&::-webkit-search-cancel-button]:hidden"
            />
            {query && (
              <Button
                variant="ghost-muted"
                size="icon-micro"
                aria-label="Clear thread search"
                onClick={() => {
                  setQuery("");
                  search.current?.focus();
                }}
              >
                <XIcon className="size-3" />
              </Button>
            )}
          </div>
        </div>
      )}
      {org && (
        <div className="px-2 pb-1">
          <AssistantLink />
        </div>
      )}
      <nav className="flex min-h-0 flex-1 flex-col overflow-y-auto px-2 pb-2">
        {project && query.trim() ? (
          <SearchResults project={project} query={query.trim()} onClose={() => setQuery("")} />
        ) : (
          <SidebarThreads key={org?.id ?? "empty"} project={project} projects={projects} oneOffProject={oneOffProject} canAddProject={!!org} />
        )}
      </nav>
      <div className="space-y-0.5 border-t px-2 py-2">
        <UndoNotice />
        <Link to="/machines" className={cn(row, "h-8 max-md:h-11 text-sidebar-muted-foreground hover:text-foreground")} activeProps={{ className: "bg-sidebar-row-active text-foreground" }}>
          <HexagonIcon className="size-4 text-machine" /> Machines
        </Link>
        <Link to="/fleet" className={cn(row, "h-8 max-md:h-11 text-sidebar-muted-foreground hover:text-foreground")} activeProps={{ className: "bg-sidebar-row-active text-foreground" }}>
          <ServerIcon className="size-4" /> Fleet
        </Link>
        <Link to="/settings" className={cn(row, "h-8 max-md:h-11 text-sidebar-muted-foreground hover:text-foreground")} activeProps={{ className: "bg-sidebar-row-active text-foreground" }}>
          <SettingsIcon className="size-4" /> Settings
        </Link>
        <div className="px-2.5 pt-2">
          <Me />
        </div>
      </div>
      {!drawer && <ResizeHandle />}
    </aside>
  );
}

/** Your assistant (docs/assistant.md), with its unread notices. */
function AssistantLink() {
  const { unread, urgent } = useAssistantBadge();
  return (
    <Link to="/assistant" className={cn(row, "h-8 max-md:h-11 text-sidebar-muted-foreground hover:text-foreground")} activeProps={{ className: "bg-sidebar-row-active text-foreground" }}>
      <BotIcon className="size-4" /> Assistant
      {unread > 0 && (
        <span
          className={cn(
            "ml-auto rounded-full px-1.5 text-[0.625rem] leading-4 font-medium tabular-nums",
            urgent > 0 ? "bg-destructive text-white" : "bg-primary text-primary-foreground",
          )}
          aria-label={urgent > 0 ? `${unread} unread, ${urgent} need you` : `${unread} unread`}
        >
          {unread}
        </span>
      )}
    </Link>
  );
}

/** The sidebar's right edge, dragged to set its width (T3 Code's sidebar rail); kept once the drag ends. */
function ResizeHandle() {
  const width = useUi((s) => s.sidebar.width);
  const setSidebar = useUi((s) => s.setSidebar);
  const start = useRef<{ x: number; width: number } | null>(null);
  const [dragging, setDragging] = useState(false);
  const end = () => {
    start.current = null;
    setDragging(false);
  };
  return (
    <div
      role="separator"
      aria-orientation="vertical"
      aria-label="Resize the sidebar"
      className="group absolute inset-y-0 -right-1 z-10 w-2 cursor-col-resize"
      onPointerDown={(e) => {
        e.currentTarget.setPointerCapture(e.pointerId);
        start.current = { x: e.clientX, width: Math.min(width, maxWidth()) };
        setDragging(true);
      }}
      onPointerMove={(e) => {
        if (!start.current) return;
        const next = start.current.width + (e.clientX - start.current.x);
        setSidebar({ width: Math.round(Math.max(MIN_SIDEBAR, Math.min(next, maxWidth()))) });
      }}
      onPointerUp={end}
      onPointerCancel={end}
      onLostPointerCapture={end}
    >
      <span className={cn("absolute inset-y-0 left-1 w-px transition-colors group-hover:bg-border", dragging && "bg-primary/60 group-hover:bg-primary/60")} />
    </div>
  );
}

/** The last thread action, with its undo (T3 Code's SidebarThreadUndoNotice). */
function UndoNotice() {
  const notice = useThreadUndo((s) => s.notice);
  if (!notice) return null;
  return (
    <div role="status" className="flex h-6 items-center gap-1 px-2.5 text-2xs text-sidebar-muted-foreground">
      <span className="min-w-0 truncate">{undoSummary(notice)},</span>
      <button type="button" className="inline-flex shrink-0 items-center gap-1 hover:text-foreground" onClick={() => undoLatest()}>
        <Undo2Icon className="size-3" /> {shortcutLabel("thread.undo")} to undo
      </button>
    </div>
  );
}

/** A project's folder (T3 Code's SidebarProjectFolderHeader): its chevron opens and closes it, its name goes into the project. */
function ProjectFolder({ project, current, open, onOpen, children }: { project: Project; current: boolean; open: boolean; onOpen(open: boolean): void; children?: ReactNode }) {
  const navigate = useNavigate();
  const qc = useQueryClient();
  const [renaming, setRenaming] = useState<string | null>(null);
  const [deleting, setDeleting] = useState(false);
  const rename = useMutation({
    mutationFn: (display: string) =>
      call(api.PATCH("/v1/projects/{project}", { params: { path: { project: project.id } }, body: { name: slug(display), display_name: display } })),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ["projects"] }),
    onError: (e) => notify(`Failed to rename the project: ${errorMessage(e)}`),
  });
  const remove = useMutation({
    mutationFn: () => call(api.DELETE("/v1/projects/{project}", { params: { path: { project: project.id } } })),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: ["projects"] });
      if (current) void navigate({ to: "/" });
    },
    // A fresh sign-in, if it wants one, is asked for by the prompt (§18.2).
    onError: (e) => notify(`Failed to delete the project: ${errorMessage(e)}`),
  });
  const commit = () => {
    const display = renaming?.trim() ?? "";
    setRenaming(null);
    if (slug(display) && display !== project.display_name) rename.mutate(display);
  };
  return (
    <li className="list-none">
      <div className="group/project-folder relative">
        {renaming !== null ? (
          <div className={cn(row, "h-8 max-md:h-11")}>
            <FolderIcon className="ms-6 size-4 shrink-0 text-sidebar-muted-foreground" />
            <input
              autoFocus
              aria-label="Project name"
              value={renaming}
              onChange={(e) => setRenaming(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") commit();
                if (e.key === "Escape") setRenaming(null);
              }}
              onBlur={commit}
              className="min-w-0 flex-1 rounded-sm bg-background px-1 text-sm max-md:text-base outline-none ring-1 ring-ring"
            />
          </div>
        ) : (
          <button
            type="button"
            aria-label={`${open ? "Close" : "Open"} ${project.display_name}`}
            aria-expanded={open}
            onClick={() => onOpen(!open)}
            onDoubleClick={() => setRenaming(project.display_name)}
            className={cn(row, "group h-8 w-full cursor-pointer ps-1 pe-14 text-left max-md:h-11 max-md:pe-24")}
          >
            <span className="-me-2.5 flex w-7 shrink-0 items-center justify-center text-sidebar-muted-foreground group-hover:text-sidebar-foreground">
              <ChevronRightIcon className={cn("size-3.5 shrink-0 transition-transform duration-150", open && "rotate-90")} />
            </span>
            <FolderIcon className="size-4 shrink-0 text-sidebar-muted-foreground" />
            <span className="min-w-0 flex-1 truncate text-sm font-medium text-sidebar-foreground/90">{project.display_name}</span>
          </button>
        )}
        {renaming === null && (
          <span className="absolute inset-y-0 right-1 flex items-center gap-0.5 opacity-0 max-md:opacity-100 focus-within:opacity-100 group-hover/project-folder:opacity-100 pointer-coarse:opacity-100">
            <Tooltip>
              <TooltipTrigger
                render={
                  <Button
                    size="icon-micro"
                    variant="ghost-muted"
                    aria-label={`New thread in ${project.display_name}`}
                    onClick={() => void navigate({ to: "/projects/$projectId", params: { projectId: project.id } })}
                  />
                }
              >
                <SquarePenIcon />
              </TooltipTrigger>
              <TooltipPopup>New thread in {project.display_name}</TooltipPopup>
            </Tooltip>
            <Menu>
              <MenuTrigger render={<Button size="icon-micro" variant="ghost-muted" aria-label={`${project.display_name} actions`} />}>
                <EllipsisIcon />
              </MenuTrigger>
              <MenuPopup align="end">
                <MenuItem onClick={() => setRenaming(project.display_name)}>
                  <PencilIcon /> Rename project
                </MenuItem>
                {project.boards && !project.one_off_for && (
                  <MenuItem onClick={() => openNewBoard(project)}>
                    <SquareKanbanIcon /> New board
                  </MenuItem>
                )}
                <MenuItem onClick={() => void navigate({ to: "/projects/$projectId/settings", params: { projectId: project.id } })}>
                  <Settings2Icon /> Project settings
                </MenuItem>
                <MenuSeparator />
                <MenuItem variant="destructive" onClick={() => setDeleting(true)}>
                  <Trash2Icon /> Delete project
                </MenuItem>
              </MenuPopup>
            </Menu>
          </span>
        )}
      </div>
      {children}
      <ConfirmDialog
        open={deleting}
        onOpenChange={setDeleting}
        title={`Delete project "${project.display_name}"?`}
        description="Its memberships go with it. A project that still has threads or machines can't be deleted."
        action="Delete"
        onConfirm={() => remove.mutate()}
      />
    </li>
  );
}

/** A project's boards (docs/boards.md §6), over its threads in its folder. */
function ProjectBoards({ project }: { project: Project }) {
  const boards = useQuery(boardsQuery(project.id)).data ?? [];
  const { boardId } = useParams({ strict: false }) as { boardId?: string };
  const drawer = useNavDrawer();
  if (boards.length === 0) return null;
  return (
    <ul className="mt-0.5 space-y-0.5" aria-label={`${project.display_name} boards`}>
      {boards.map((b) => (
        <li key={b.id} className="list-none">
          <Link
            to="/projects/$projectId/boards/$boardId"
            params={{ projectId: project.id, boardId: b.id }}
            onClick={() => drawer.setOpen(false)}
            aria-current={b.id === boardId ? "page" : undefined}
            className={cn(row, "h-8 ps-9 pe-2.5 max-md:h-11", b.id === boardId && "bg-sidebar-row-active")}
          >
            <SquareKanbanIcon className="size-3.5 shrink-0 text-sidebar-muted-foreground" />
            <span className="min-w-0 flex-1 truncate text-sm text-sidebar-foreground/90">{b.name}</span>
            <span className="text-xs tabular-nums text-sidebar-muted-foreground">{b.columns.reduce((n, c) => n + c.cards, 0)}</span>
          </Link>
        </li>
      ))}
    </ul>
  );
}

/** The time, each minute and at the next snooze's wake (T3 Code's useSnoozeWakeClock). */
function useNow(threads: Thread[]): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const id = setInterval(() => setNow(Date.now()), 60_000);
    return () => clearInterval(id);
  }, []);
  const next = Math.min(...threads.map((t) => (t.snoozed_until ? Date.parse(t.snoozed_until) : Infinity)).filter((w) => w > now));
  useEffect(() => {
    if (!Number.isFinite(next)) return;
    const id = setTimeout(() => setNow(Date.now()), Math.min(next - Date.now() + 50, 2 ** 31 - 1));
    return () => clearTimeout(id);
  }, [next]);
  return now;
}


/**
 * The thread on screen as the list has it: a sub-agent isn't listed, so its
 * nearest listed ancestor stands for it (T3 Code's resolveSidebarRowThreadId).
 * Sub-agents go at most three deep.
 */
function useListedThread(id: string | undefined): string | undefined {
  const p1 = useQuery({ ...threadQuery(id ?? ""), enabled: !!id }).data?.thread.spawned_by ?? undefined;
  const p2 = useQuery({ ...threadQuery(p1 ?? ""), enabled: !!p1 }).data?.thread.spawned_by ?? undefined;
  const p3 = useQuery({ ...threadQuery(p2 ?? ""), enabled: !!p2 }).data?.thread.spawned_by ?? undefined;
  return p3 ?? p2 ?? p1 ?? id;
}

function SidebarThreads({ project, projects, oneOffProject, canAddProject }: {
  project?: Project;
  projects: Project[];
  oneOffProject?: Project;
  canAddProject: boolean;
}) {
  const scopedProjects = useMemo(() => [...projects, ...(oneOffProject ? [oneOffProject] : [])], [projects, oneOffProject]);
  const queries = useQueries({ queries: scopedProjects.map((p) => threadsQuery(p.id)) });
  const threads = queries[scopedProjects.findIndex((p) => p.id === project?.id)];
  const { threadId: routed } = useParams({ strict: false }) as { threadId?: string };
  const threadId = useListedThread(routed);
  const navigate = useNavigate();
  const qc = useQueryClient();
  const list = queries.flatMap((q, i) => (q.data ?? []).filter((t) => t.project === scopedProjects[i].id));
  const days = useUi((s) => s.autoSettleDays);
  const open = useUi((s) => s.shelves);
  const setShelf = useUi((s) => s.setShelf);
  const drafts = useUi((s) => s.drafts);
  const files = useDrafts((s) => s.files);
  const selected = useThreadSelection((s) => s.ids);
  const now = useNow(list);
  const allShelves = shelve(list, now, days);
  // Each project folder opens and closes on its own, and stays so (T3 Code's projectExpandedById); going into a
  // project opens its folder, and nothing closes on its own.
  const folders = useUi((s) => s.folders);
  const setFolder = useUi((s) => s.setFolder);
  useEffect(() => {
    if (project) setFolder(project.id, true);
  }, [project, setFolder]);
  const [settledShown, setSettledShown] = useState(SETTLED_INITIAL);
  const [renaming, setRenaming] = useState<{ id: string; title: string } | null>(null);
  const [drag, setDrag] = useState<Drag | null>(null);
  const compact = useCompact();
  // A row's context menu (T3 Code's thread actions), where it was opened.
  const [menu, setMenu] = useState<{ threads: Thread[]; x: number; y: number } | null>(null);
  const [menuOpen, setMenuOpen] = useState(false);
  const actions = useThreadActions({ onRename: (t) => setRenaming({ id: t.id, title: t.title }) });

  // A closed shelf still shows the thread you're on (T3 Code's routeThreadOnly).
  const shown = (shelf: Shelf, ts: Thread[]) => (open[shelf] ? ts : ts.filter((t) => t.id === threadId));
  const settledRows = shown("settled", allShelves.settled.slice(0, settledShown));
  if (!settledRows.some((t) => t.id === threadId)) settledRows.push(...allShelves.settled.filter((t) => t.id === threadId));
  // Each folder's threads show while it is open, and closed, the thread you're on. The one-off threads are a folder too.
  const groups: Folder[] = [...(oneOffProject ? [oneOffProject] : []), ...projects].map((p) => {
    const mine = (ts: Thread[]) => ts.filter((t) => t.project === p.id);
    const sh = { pinned: mine(allShelves.pinned), active: mine(allShelves.active), snoozed: mine(allShelves.snoozed) };
    const isOpen = folders[p.id] ?? true;
    const keep = (ts: Thread[]) => (isOpen ? ts : ts.filter((t) => t.id === threadId));
    const as = (section: Section) => (thread: Thread) => ({ thread, section });
    const rows = [
      ...keep(sh.pinned).map(as("pinned")),
      ...keep(sh.active).map(as("active")),
      ...keep(shown("snoozed", sh.snoozed)).map(as("snoozed")),
    ];
    return { project: p, open: isOpen, shelves: sh, rows, query: queries[scopedProjects.findIndex((x) => x.id === p.id)] };
  });
  const order: { thread: Thread; section: Section }[] = [
    ...groups.flatMap((g) => g.rows),
    ...settledRows.map((thread) => ({ thread, section: "settled" as const })),
  ];
  const ids = order.map((r) => r.thread.id);
  const listed = listItems(
    groups.filter((g) => g.open).map((g) => ({ project: g.project.id, rows: g.rows, snoozed: g.shelves.snoozed.length > 0 })),
    settledRows,
  );
  const inList = new Set(listed.flatMap((i) => (i.kind === "thread" ? [i.id] : [])));

  const rename = useMutation({
    mutationFn: ({ id, title }: { id: string; title: string }) => call(api.PATCH("/v1/threads/{id}", { params: { path: { id } }, body: { title } })),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ["threads"] }),
    onError: (e) => notify(`Failed to rename the thread: ${errorMessage(e)}`),
  });
  const commitRename = () => {
    if (!renaming) return;
    const t = list.find((x) => x.id === renaming.id);
    setRenaming(null);
    const title = renaming.title.trim();
    if (t && title && title !== t.title) {
      qc.setQueryData(threadsQuery(t.project).queryKey, (l) => l?.map((x) => (x.id === t.id ? { ...x, title } : x)));
      rename.mutate({ id: t.id, title });
    }
  };

  // Dragging rows (T3 Code's sidebar drag): among the sections to pin, unpin, settle, un-settle or wake
  // them, and out of the list onto the chat to mention them.
  const sectionOf = (id: string) => order.find((r) => r.thread.id === id)?.section;
  const pinsOf = (pid: string | null) => allShelves.pinned.filter((t) => t.project === pid);
  const activeOf = (pid: string | null) => allShelves.active.filter((t) => t.project === pid);
  const valid = (activeId: string, overId: string) => {
    const t = list.find((x) => x.id === activeId);
    const from = sectionOf(activeId);
    const target = dropTarget(listed, activeId, overId);
    if (!t || !from || !target) return false;
    // A thread stays in its own project's folder.
    if (target.section !== "settled" && t.project !== target.project) return false;
    return planDrop(t, from, target, pinsOf(target.project), activeOf(target.project)) !== null;
  };
  const drop = (activeId: string, overId: string) => {
    const t = list.find((x) => x.id === activeId);
    const from = sectionOf(activeId);
    const target = dropTarget(listed, activeId, overId);
    if (!t || !from || !target || !valid(activeId, overId)) return;
    const plan = planDrop(t, from, target, pinsOf(target.project), activeOf(target.project))!;
    for (const { id, patch } of plan.renumber) {
      const x = list.find((y) => y.id === id);
      if (x) void patchThread(qc, cached(qc, x), patch).catch((e) => notify(`Failed to reorder threads: ${errorMessage(e)}`));
    }
    if (plan.patch) void actions.change([t], plan.patch);
  };
  /** What a drop onto the chat mentions: the dragged thread, or every selected one with it. */
  const mentions = (id: string) => {
    const sel = useThreadSelection.getState().ids;
    const threads = sel.includes(id) ? list.filter((x) => sel.includes(x.id)) : list.filter((x) => x.id === id);
    return threads.map((x) => threadMention(x.title || "Untitled", threadUrl(window.location.origin, x.project, x.id))).join(" ");
  };
  const sensors = useSensors(useSensor(PointerSensor, { activationConstraint: { distance: DRAG_DISTANCE } }));
  const out = useRef<ChatDrop | null>(null);
  const onDragStart = (e: DragStartEvent) => {
    const id = String(e.active.id);
    const from = sectionOf(id);
    if (!from) return;
    const down = e.activatorEvent instanceof PointerEvent ? e.activatorEvent : null;
    const start = down ? { x: down.clientX, y: down.clientY } : null;
    // The row's sides are the list's: past them is out over the chat.
    const rect = down?.target instanceof Element ? down.target.closest("li")?.getBoundingClientRect() : undefined;
    out.current?.cancel();
    out.current = start && rect ? chatDrop(mentions(id), start, { left: rect.left, right: rect.right }) : null;
    const sel = useThreadSelection.getState().ids;
    const t = list.find((x) => x.id === id);
    const target = from === "snoozed" ? null : from;
    setDrag({ id, from, target, targetProject: target && target !== "settled" ? (t?.project ?? null) : null, out: false, count: sel.includes(id) ? sel.length : 1 });
  };
  const onDragMove = (_e: DragMoveEvent) => {
    const o = out.current?.move() ?? false;
    setDrag((d) => (d && d.out !== o ? { ...d, out: o } : d));
  };
  const onDragOver = (e: { active: { id: string | number }; over: { id: string | number } | null }) => {
    const target = e.over && valid(String(e.active.id), String(e.over.id)) ? dropTarget(listed, String(e.active.id), String(e.over.id)) : null;
    const section = target?.section ?? null;
    const targetProject = target?.project ?? null;
    setDrag((d) => (d && (d.target !== section || d.targetProject !== targetProject) ? { ...d, target: section, targetProject } : d));
  };
  const onDragEnd = (e: DragEndEvent) => {
    const chat = out.current;
    out.current = null;
    setDrag(null);
    swallowClick();
    if (chat?.drop()) return;
    if (e.over) drop(String(e.active.id), String(e.over.id));
  };
  const onDragCancel = () => {
    out.current?.cancel();
    out.current = null;
    setDrag(null);
  };
  const dragged = drag && list.find((x) => x.id === drag.id);

  const discardDraft = (t: Thread) => {
    const ui = useUi.getState();
    const store = useDrafts.getState();
    const text = ui.drafts[t.id] ?? "";
    const kept = store.files[t.id] ?? [];
    ui.setDraft(t.id, "");
    store.setFiles(t.id, []);
    offerUndo("Discarded", () => {
      useUi.getState().setDraft(t.id, text);
      useDrafts.getState().setFiles(t.id, kept);
    });
  };

  // j / k move between the listed threads (§15.1), unless you're typing; mod+Shift+[ and ] from anywhere (T3 Code's thread.previous and thread.next).
  useEffect(() => {
    const go = (t: Thread | undefined) =>
      t && void navigate({ to: "/projects/$projectId/threads/$threadId", params: { projectId: t.project, threadId: t.id } });
    const onKey = (e: KeyboardEvent) => {
      const t = e.target as HTMLElement;
      const i = order.findIndex((x) => x.thread.id === threadId);
      if (matches("thread.previous", e) || matches("thread.next", e)) {
        if (e.defaultPrevented || document.querySelector("[data-command-palette]")) return;
        const previous = matches("thread.previous", e);
        const next = i < 0 ? order[previous ? order.length - 1 : 0] : order[previous ? i - 1 : i + 1];
        if (!next) return;
        e.preventDefault();
        e.stopPropagation();
        go(next.thread);
        return;
      }
      if (e.key === "Escape" && useThreadSelection.getState().ids.length) clearSelection();
      if (e.metaKey || e.ctrlKey || e.altKey || t.closest("input, textarea, select, [contenteditable], [data-terminal-id]")) return;
      if (e.key !== "j" && e.key !== "k") return;
      go(order[e.key === "j" ? i + 1 : i <= 0 ? 0 : i - 1]?.thread);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  });

  const anchor = menu && {
    getBoundingClientRect: () => ({ x: menu.x, y: menu.y, left: menu.x, top: menu.y, right: menu.x, bottom: menu.y, width: 0, height: 0, toJSON: () => ({}) }),
  };
  const menuThreads = menu?.threads ?? [];
  const items =
    menuThreads.length > 1
      ? bulkActionItems(menuThreads, new Date())
      : menuThreads[0]
        ? threadActionItems({
            thread: menuThreads[0],
            now: new Date(),
            days,
            canFind: true,
            boards: !!scopedProjects.find((p) => p.id === menuThreads[0].project)?.boards,
            shortcuts: { pin: shortcutLabel("thread.pin"), settle: shortcutLabel("thread.settle") },
            regenerating: actions.regenerating === menuThreads[0].id,
          })
        : [];

  const renderRow = ({ thread: t, section }: { thread: Thread; section: Section }) => (
    <ThreadRow
      key={t.id}
      thread={t}
      section={section}
      now={now}
      active={t.id === threadId}
      selected={selected.includes(t.id)}
      draft={!!drafts[t.id]?.trim() || !!files[t.id]?.length}
      renaming={renaming?.id === t.id ? renaming.title : null}
      dragging={!!drag}
      draggable={!compact && renaming?.id !== t.id && inList.has(t.id)}
      onRename={(title) => setRenaming({ id: t.id, title })}
      onCommitRename={commitRename}
      onCancelRename={() => setRenaming(null)}
      onPick={(range) => pick(t.id, ids, range)}
      onContextMenu={(x, y) => {
        const sel = useThreadSelection.getState().ids;
        const threads = sel.includes(t.id) && sel.length > 1 ? list.filter((x) => sel.includes(x.id)) : [t];
        setMenu({ threads, x, y });
        setMenuOpen(true);
      }}
      onAction={(id) => void actions.select(id, [t])}
      onSnooze={(until) => void actions.change([t], { snoozed_until: until })}
      onDiscardDraft={() => discardDraft(t)}
    />
  );

  const renderShelf = (shelf: Shelf, label: string, g?: Folder) => {
    const all = g && shelf !== "settled" ? g.shelves[shelf] : allShelves.settled;
    if (all.length === 0 && !(shelf === "settled" && drag)) return null;
    const rows = g ? g.rows.filter((r) => r.section === shelf) : order.filter((r) => r.section === shelf);
    const more = shelf === "settled" && open.settled ? all.length - settledRows.length : 0;
    return (
      <li key={shelf} className="list-none">
        <SortableMarker marker={`${shelf}-header`} project={g?.project.id}>
        <button
          type="button"
          aria-expanded={open[shelf]}
          onClick={() => setShelf(shelf, !open[shelf])}
          className={cn(
            "flex h-8 max-md:h-11 w-full cursor-pointer items-center gap-2 rounded-md pe-2 text-left text-xs font-medium text-sidebar-muted-foreground outline-none hover:text-sidebar-foreground focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/70",
            shelf === "settled" ? "ps-2.5" : "ps-9",
            shelf === "settled" && drag && "text-sidebar-foreground",
            shelf === "settled" && drag?.target === "settled" && "text-primary hover:text-primary",
          )}
        >
          <span className="min-w-0 truncate">{label}</span>
          <span aria-hidden className={cn("h-px min-w-2 flex-1 bg-sidebar-border/50", shelf !== "settled" && "invisible")} />
          <span className="font-normal tabular-nums">{all.length}</span>
          <ChevronDownIcon aria-hidden className={cn("size-3 shrink-0 transition-transform", !open[shelf] && "-rotate-90")} />
        </button>
        </SortableMarker>
        {shelf === "settled" && (
          <ul>
            <Placeholder
              marker="settled-placeholder"
              label="Settled"
              hint={!!drag && (rows.length === 0 || (drag.from === "settled" && rows.length === 1 && drag.target !== null && drag.target !== "settled"))}
              target={drag?.target === "settled"}
            />
          </ul>
        )}
        {rows.length > 0 && <ul className="space-y-0.5">{rows.map(renderRow)}</ul>}
        {more > 0 && (
          <button
            type="button"
            onClick={() => setSettledShown((n) => n + SETTLED_PAGE)}
            className="flex h-9 w-full cursor-pointer items-center gap-2.5 rounded-md px-2.5 text-left text-sm text-sidebar-muted-foreground hover:bg-sidebar-row-hover hover:text-sidebar-foreground"
          >
            <ChevronDownIcon aria-hidden className="size-4 shrink-0" />
            Show {Math.min(more, SETTLED_PAGE)} more
          </button>
        )}
      </li>
    );
  };

  const threadsOf = (g: Folder | undefined) => {
    if (!g) return null;
    const { project: p, query } = g;
    if (!g.open) return g.rows.length > 0 && <ul className="mt-0.5 space-y-0.5" aria-label={`${p.display_name} threads`}>{g.rows.map(renderRow)}</ul>;
    if (query?.isPending) return <div className="py-1 ps-9 pe-2"><Rows n={2} /></div>;
    if (query?.isError) return <p className="ps-9 text-xs text-sidebar-muted-foreground">{query.error.message}</p>;
    const here = (section: DropSection) => drag?.target === section && drag.targetProject === p.id;
    const active = g.shelves.active;
    return (
      <ul className="mt-0.5 space-y-0.5" aria-label={p.one_off_for ? "One-off threads" : `${p.display_name} threads`}>
        {/* One list, so a row that changes section stays the same element. */}
        {[
          <Boundary key="pinned-header" marker="pinned-header" project={p.id} label="Pinned" visible={!!drag} target={here("pinned")} />,
          ...g.rows.filter((r) => r.section === "pinned").map(renderRow),
          <Boundary key="pinned-divider" marker="pinned-divider" project={p.id} label="Active" visible={!!drag} target={here("active")} />,
          <Placeholder
            key="active-placeholder"
            marker="active-placeholder"
            project={p.id}
            label="Active"
            hint={!!drag && (active.length === 0 || (drag.from === "active" && active.length === 1 && active[0].id === drag.id && !here("active")))}
            target={here("active")}
          />,
          ...g.rows.filter((r) => r.section === "active").map(renderRow),
        ]}
        {query?.data?.length === 0 && <li className="py-1 ps-9 text-xs text-sidebar-muted-foreground">No threads yet</li>}
        {!drag && !!query?.data?.length && g.shelves.pinned.length + g.shelves.active.length + g.shelves.snoozed.length === 0 && (
          <li className="py-1 ps-9 text-xs text-sidebar-muted-foreground">All settled</li>
        )}
        {renderShelf("snoozed", "Snoozed", g)}
      </ul>
    );
  };
  const groupOf = (id: string | undefined) => groups.find((g) => g.project.id === id);
  const oneOffOpen = !!oneOffProject && (folders[oneOffProject.id] ?? true);

  return (
    <DndContext
      sensors={sensors}
      accessibility={ACCESSIBILITY}
      collisionDetection={collisionDetection((overId) => !!drag && valid(drag.id, overId))}
      measuring={MEASURING}
      autoScroll={drag?.out ? false : AUTO_SCROLL}
      onDragStart={onDragStart}
      onDragMove={onDragMove}
      onDragOver={onDragOver}
      onDragEnd={onDragEnd}
      onDragCancel={onDragCancel}
    >
      <SortableContext items={listed.map(itemId)} strategy={drag?.out ? stationary : verticalListSortingStrategy}>
      <ul className="mb-3 space-y-0.5">
        <li>
          <div className="group/project-folder relative">
            <button
              type="button"
              aria-label={`${oneOffOpen ? "Close" : "Open"} One-off threads`}
              aria-expanded={oneOffOpen}
              onClick={() => (oneOffProject ? setFolder(oneOffProject.id, !oneOffOpen) : void navigate({ to: "/one-off" }))}
              className={cn(row, "group h-8 w-full cursor-pointer ps-1 pe-8 text-left text-sm font-medium max-md:h-11")}
            >
              <span className="-me-2.5 flex w-7 shrink-0 items-center justify-center text-sidebar-muted-foreground group-hover:text-sidebar-foreground">
                <ChevronRightIcon className={cn("size-3.5 shrink-0 transition-transform duration-150", oneOffOpen && "rotate-90")} />
              </span>
              <FolderPenIcon className="size-4 shrink-0 text-sidebar-muted-foreground" />
              <span className="min-w-0 flex-1 truncate">One-off threads</span>
            </button>
            <span className="absolute inset-y-0 right-1 flex items-center opacity-0 max-md:opacity-100 focus-within:opacity-100 group-hover/project-folder:opacity-100 pointer-coarse:opacity-100">
              <Tooltip>
                <TooltipTrigger
                  render={<Button size="icon-micro" variant="ghost-muted" aria-label="New one-off thread" onClick={() => void navigate({ to: "/one-off" })} />}
                >
                  <SquarePenIcon />
                </TooltipTrigger>
                <TooltipPopup>New one-off thread</TooltipPopup>
              </Tooltip>
            </span>
          </div>
          {threadsOf(groupOf(oneOffProject?.id))}
        </li>
      </ul>
      <div className="relative flex h-7 shrink-0 max-md:h-11 items-center justify-between px-2.5 text-xs font-medium text-sidebar-muted-foreground">
        <span>Projects</span>
        {canAddProject && <NewProject />}
      </div>
      <ul className="space-y-0.5">
        {projects.map((p) => (
          <ProjectFolder key={p.id} project={p} current={p.id === project?.id} open={folders[p.id] ?? true} onOpen={(o) => setFolder(p.id, o)}>
            {(folders[p.id] ?? true) && p.boards && <ProjectBoards project={p} />}
            {threadsOf(groupOf(p.id))}
          </ProjectFolder>
        ))}
        {projects.length === 0 && <li className="px-2.5 py-1 text-xs text-sidebar-muted-foreground">Add a project to group related threads.</li>}
      </ul>
      {project && <Machines project={project} threads={threads?.data} now={now} days={days} />}
      {(allShelves.settled.length > 0 || drag) && (
        <ul aria-label="Settled threads" className="mt-auto space-y-0.5 pt-3">
          {renderShelf("settled", "Settled")}
        </ul>
      )}
      <Menu open={menuOpen && !!menu} onOpenChange={setMenuOpen}>
        <MenuPopup anchor={anchor ?? undefined} align="start" side="bottom" sideOffset={2}>
          <ThreadMenuItems
            items={items}
            onSelect={(id) => {
              setMenuOpen(false);
              if (menuThreads.length > 1) clearSelection();
              void actions.select(id, menuThreads);
            }}
          />
        </MenuPopup>
      </Menu>
      {actions.dialogs}
      </SortableContext>
      <DragOverlay className="pointer-events-none" dropAnimation={drag?.out ? null : DROP_ANIMATION} modifiers={drag?.out ? undefined : MODIFIERS}>
        {drag && dragged ? (
          drag.out ? (
            <ChatDragGhost title={dragged.title || "Untitled"} count={drag.count} />
          ) : (
            <DraggedRow thread={dragged} section={drag.from} verb={dropVerb(drag.from, drag.target)} />
          )
        ) : null}
      </DragOverlay>
    </DndContext>
  );
}

/** A drag in the sidebar: the row, the section it left and the one a drop puts it in, and whether it's out over the chat. */
type Drag = { id: string; from: Section; target: DropSection | null; targetProject: string | null; out: boolean; count: number };

/** A project's threads as its folder lists them. */
type Folder = {
  project: Project;
  open: boolean;
  shelves: Record<"pinned" | "active" | "snoozed", Thread[]>;
  rows: { thread: Thread; section: Section }[];
  query: ReturnType<typeof useQueries<ReturnType<typeof threadsQuery>[]>>[number] | undefined;
};

const DRAG_DISTANCE = 6;
// dnd-kit's 20% edge zone at full speed runs the list away while the pointer rests near the bottom (T3 Code's).
const AUTO_SCROLL = { threshold: { x: 0, y: 0.05 }, acceleration: 3 };
const MODIFIERS: Modifier[] = [restrictToVerticalAxis, restrictToFirstScrollableAncestor];
// Boundaries open and shelves appear once a drag starts, so the rows are measured as it goes.
const MEASURING = { droppable: { strategy: MeasuringStrategy.Always } };
const DROP_ANIMATION = { duration: 150, easing: "ease-out" };
// Rows drag by pointer only and the dragged row says what a drop does, so dnd-kit's live region and its
// keyboard instructions go to a node outside the page, rather than adding a status region to it.
const ACCESSIBILITY = { container: typeof document === "undefined" ? undefined : document.createElement("div") };
/** Out over the chat, the rows go back to their places. */
const stationary: SortingStrategy = () => null;
// Sortable owns drag transforms; replaying the new order after a drop would animate it twice (T3 Code's animateSidebarLayoutChanges).
const animateLayoutChanges: AnimateLayoutChanges = (args) => (args.isSorting ? defaultAnimateLayoutChanges(args) : false);
const NOT_DRAGGABLE = { draggable: true } as const;
const DRAGGABLE = { draggable: false } as const;

type ChatDrop = { move(): boolean; drop(): boolean; cancel(): void };

/** The mention as a drag's data: the browser's DataTransfer, or where there's none, what the chat reads of one. */
function transfer(mention: string): Pick<DataTransfer, "types" | "getData" | "setData" | "dropEffect" | "effectAllowed"> {
  if (typeof DataTransfer === "function") {
    const data = new DataTransfer();
    data.setData(MENTION_TYPE, mention);
    data.effectAllowed = "move";
    return data;
  }
  const data = new Map([[MENTION_TYPE, mention]]);
  return {
    get types() {
      return [...data.keys()];
    },
    getData: (type) => data.get(type) ?? "",
    setData: (type, value) => void data.set(type, value),
    dropEffect: "move",
    effectAllowed: "move",
  };
}

/** Releasing a dragged row on its own link must not follow it. */
function swallowClick() {
  const stop = (e: MouseEvent) => {
    e.preventDefault();
    e.stopPropagation();
  };
  window.addEventListener("click", stop, { capture: true, once: true });
  setTimeout(() => window.removeEventListener("click", stop, { capture: true }), 0);
}

/**
 * A row dragged sideways out of the list is a mention for the chat (T3 Code's
 * thread context drag): what's under the pointer gets the drag events a native
 * drag of the mention would give it, so the chat's drop zone takes it as one.
 */
function chatDrop(mention: string, start: { x: number; y: number }, list: { left: number; right: number }): ChatDrop {
  const data = transfer(mention);
  let point = start;
  let over: Element | null = null;
  const track = (e: PointerEvent) => (point = { x: e.clientX, y: e.clientY });
  window.addEventListener("pointermove", track, true);
  const fire = (el: Element, type: string) => {
    const e = new MouseEvent(type, { bubbles: true, cancelable: true, composed: true, clientX: point.x, clientY: point.y });
    Object.defineProperty(e, "dataTransfer", { value: data });
    el.dispatchEvent(e);
  };
  const outside = () => point.x < list.left || point.x > list.right;
  const leave = () => {
    if (over) fire(over, "dragleave");
    over = null;
  };
  const done = () => {
    window.removeEventListener("pointermove", track, true);
    leave();
  };
  return {
    move() {
      if (!outside()) {
        leave();
        return false;
      }
      const el = document.elementFromPoint?.(point.x, point.y) ?? null;
      if (el !== over) {
        leave();
        if (el) fire(el, "dragenter");
        over = el;
      }
      if (over) fire(over, "dragover");
      return true;
    },
    drop() {
      const el = outside() ? over : null;
      over = null;
      if (el) fire(el, "drop");
      done();
      return outside();
    },
    cancel: done,
  };
}

/** A place in the list that isn't a thread: a section's edge, which a drag lands rows against (T3 Code's SortableSidebarMarker). */
function SortableMarker({ marker, project, li, className, children }: { marker: Marker; project?: string; li?: boolean; className?: string; children?: ReactNode }) {
  const { setNodeRef, transform, transition } = useSortable({ id: markerId(marker, project), disabled: NOT_DRAGGABLE, animateLayoutChanges });
  const Tag = li ? "li" : "div";
  return (
    <Tag ref={setNodeRef} data-testid={markerId(marker, project)} className={cn(li && "list-none", className)} style={{ transform: CSS.Translate.toString(transform), transition }}>
      {children}
    </Tag>
  );
}

/** Where pins end and active threads start, named while a row is dragged (T3 Code's SidebarDragBoundary). */
function Boundary({ marker, project, label, visible, target }: { marker: Marker; project?: string; label: string; visible: boolean; target: boolean }) {
  return (
    <SortableMarker li marker={marker} project={project} className="pointer-events-none">
      {visible && (
        <div className="flex h-5 items-center gap-2 ps-9 pe-2">
          <span className={cn("shrink-0 text-xs font-medium", target ? "text-primary" : "text-sidebar-foreground/80")}>{label}</span>
          <span aria-hidden className={cn("h-px flex-1", target ? "bg-primary/50" : "bg-sidebar-foreground/25")} />
        </div>
      )}
    </SortableMarker>
  );
}

/** An empty section's place to drop a row in (T3 Code's SidebarSectionPlaceholder). */
function Placeholder({ marker, project, label, hint, target }: { marker: Marker; project?: string; label: string; hint: boolean; target: boolean }) {
  return (
    <SortableMarker li marker={marker} project={project}>
      {hint && (
        <div
          className={cn(
            "mx-0.5 flex h-9 items-center justify-center rounded-md border border-dashed border-sidebar-foreground/25 text-xs text-sidebar-foreground/80",
            target && "border-primary/40 bg-primary/5 text-primary",
          )}
        >
          {label}
        </div>
      )}
    </SortableMarker>
  );
}

const VERBS: Record<DropVerb, { icon: typeof PinIcon; label: string }> = {
  pin: { icon: PinIcon, label: "Pin" },
  unpin: { icon: PinOffIcon, label: "Unpin" },
  settle: { icon: CircleCheckIcon, label: "Settle" },
  unsettle: { icon: Undo2Icon, label: "Un-settle" },
  wake: { icon: AlarmClockOffIcon, label: "Wake" },
};

/** The row under the pointer while it's dragged, saying what dropping it does (T3 Code's drop verb badge). */
function DraggedRow({ thread, section, verb }: { thread: Thread; section: Section; verb: DropVerb | null }) {
  const v = verb && VERBS[verb];
  return (
    <div
      data-dragged-row={thread.id}
      className={cn(
        "flex h-9 max-md:min-h-11 w-full cursor-grabbing items-center gap-2 rounded-md bg-sidebar bg-linear-to-b from-sidebar-row-active to-sidebar-row-active pe-2.5 text-sidebar-foreground shadow-lg",
        section === "settled" ? "ps-2.5" : "ps-9",
      )}
    >
      <span className="min-w-0 flex-1 truncate text-sm font-medium text-foreground">{thread.title || "Untitled"}</span>
      {v && (
        <span role="status" className="pointer-events-none inline-flex h-5 shrink-0 items-center gap-1 rounded-sm border border-primary/40 bg-primary/10 px-1.5 text-2xs font-medium text-primary">
          <v.icon aria-hidden className="size-3" />
          {v.label}
        </span>
      )}
    </div>
  );
}

/** Out over the chat, what follows the pointer: the thread, or how many (T3 Code's thread context drag ghost). */
function ChatDragGhost({ title, count }: { title: string; count: number }) {
  return (
    <div className="pointer-events-none inline-flex max-w-64 items-center gap-1.5 rounded-full border bg-popover px-3 py-1.5 text-xs font-medium text-popover-foreground shadow-lg">
      <span className="truncate">{count > 1 ? `${count} threads` : title}</span>
    </div>
  );
}

const STATUS_ICONS: Record<RowStatus["label"], typeof CircleDashedIcon> = {
  Working: CircleDashedIcon,
  Waiting: CircleDotDashedIcon,
  Approval: ShieldQuestionIcon,
  Input: MessageCircleQuestionIcon,
  Failed: CircleAlertIcon,
  Paused: ClockIcon,
  Woke: AlarmClockIcon,
  Done: CircleCheckIcon,
};

function RowButton({ label, onClick, children }: { label: string; onClick(): void; children: ReactNode }) {
  return (
    <Tooltip>
      <TooltipTrigger
        render={
          <button
            type="button"
            aria-label={label}
            onClick={(e) => {
              e.stopPropagation();
              onClick();
            }}
            className="inline-flex h-6 cursor-pointer items-center rounded-md px-1.5 text-muted-foreground outline-none hover:text-foreground focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
          />
        }
      >
        {children}
      </TooltipTrigger>
      <TooltipPopup side="top">{label}</TooltipPopup>
    </Tooltip>
  );
}

/** The snooze presets and Custom… (T3 Code's SnoozeMenuButton). */
function SnoozeButton({ onSnooze, onOpenChange }: { onSnooze(until: string): void; onOpenChange(open: boolean): void }) {
  const [open, setOpen] = useState(false);
  const presets = open ? snoozePresets(new Date()) : [];
  const change = (o: boolean) => {
    setOpen(o);
    onOpenChange(o);
  };
  return (
    <Menu open={open} onOpenChange={change}>
      <Tooltip>
        <TooltipTrigger
          render={
            <MenuTrigger
              render={
                <button
                  type="button"
                  aria-label="Snooze thread"
                  className="inline-flex h-6 cursor-pointer items-center rounded-md px-1.5 text-muted-foreground outline-none hover:text-foreground focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
                />
              }
            />
          }
        >
          <ClockIcon className="size-3" />
        </TooltipTrigger>
        <TooltipPopup>Snooze thread</TooltipPopup>
      </Tooltip>
      <MenuPopup side="bottom" align="end">
        {presets.map((p) => (
          <MenuItem key={p.id} onClick={() => onSnooze(p.until)}>
            {p.label}
            <MenuItemDetail>{p.when}</MenuItemDetail>
          </MenuItem>
        ))}
        {presets.length > 0 && <MenuSeparator />}
        <MenuItem
          onClick={async () => {
            const until = await requestCustomSnooze();
            if (until) onSnooze(until);
          }}
        >
          Custom…
        </MenuItem>
      </MenuPopup>
    </Menu>
  );
}

type RowProps = {
  thread: Thread;
  section: Section;
  now: number;
  active: boolean;
  selected: boolean;
  draft: boolean;
  /** The title being typed, while renaming. */
  renaming: string | null;
  /** A row is being dragged. */
  dragging: boolean;
  /** It may be dragged: to another section, or onto the chat. */
  draggable: boolean;
  onRename(title: string): void;
  onCommitRename(): void;
  onCancelRename(): void;
  onPick(range: boolean): void;
  onContextMenu(x: number, y: number): void;
  onAction(id: "pin" | "unpin" | "settle" | "unsettle" | "wake"): void;
  onSnooze(until: string): void;
  onDiscardDraft(): void;
};

/** A thread's row (T3 Code's SidebarThreadRow, one line): its status or age, and on hover its actions. */
function ThreadRow(p: RowProps) {
  const t = p.thread;
  const compact = useCompact();
  const [snoozing, setSnoozing] = useState(false);
  const sortable = useSortable({ id: t.id, disabled: p.draggable && !compact ? DRAGGABLE : NOT_DRAGGABLE, animateLayoutChanges });
  const press = useRef<{ x: number; y: number; timer: ReturnType<typeof setTimeout> } | null>(null);
  const held = useRef(false);
  const cancelPress = () => {
    if (press.current) clearTimeout(press.current.timer);
    press.current = null;
  };
  useEffect(() => cancelPress, []);
  // The thread on screen is seen as it goes, so it's never "Done".
  const shownStatus = rowStatus(t, p.now);
  const status = p.active && shownStatus?.label === "Done" ? null : shownStatus;
  const Icon = status && STATUS_ICONS[status.label];
  const title = t.title || "Untitled";
  const recede = p.section === "settled" && !p.active;
  return (
    <li
      ref={sortable.setNodeRef}
      data-thread-item={t.id}
      // The pointer drags it (T3 Code's SortableThreadRow); where it was stays open as the place it lands.
      {...sortable.listeners}
      style={{ transform: CSS.Translate.toString(sortable.transform), transition: sortable.transition }}
      className={cn("group/sidebar-row relative list-none", sortable.isDragging && "opacity-40")}
    >
      {p.renaming !== null ? (
        <div className={cn("flex h-9 items-center gap-2 rounded-md bg-sidebar-row-active pe-2.5", p.section === "settled" ? "ps-2.5" : "ps-9")}>
          <input
            autoFocus
            aria-label="Thread title"
            value={p.renaming}
            onChange={(e) => p.onRename(e.target.value)}
            onFocus={(e) => e.target.select()}
            onKeyDown={(e) => {
              if (e.key === "Enter") p.onCommitRename();
              if (e.key === "Escape") p.onCancelRename();
            }}
            onBlur={p.onCommitRename}
            className="min-w-0 flex-1 rounded-sm bg-background px-1 text-sm max-md:text-base outline-none ring-1 ring-ring"
          />
        </div>
      ) : (
        <Tooltip disabled={compact || snoozing || p.dragging}>
          <TooltipTrigger
            delay={700}
            render={
              <Link
                to="/projects/$projectId/threads/$threadId"
                params={{ projectId: t.project, threadId: t.id }}
                // The sidebar drags it, not the browser's link drag.
                draggable={false}
                onTouchStart={(e) => {
                  cancelPress();
                  held.current = false;
                  if (e.touches.length !== 1) return;
                  const { clientX: x, clientY: y } = e.touches[0];
                  press.current = {
                    x, y,
                    timer: setTimeout(() => {
                      held.current = true;
                    }, 500),
                  };
                }}
                onTouchMove={(e) => {
                  const touch = e.touches[0];
                  if (press.current && (!touch || Math.hypot(touch.clientX - press.current.x, touch.clientY - press.current.y) > 10)) cancelPress();
                }}
                onTouchEnd={(e) => {
                  const source = held.current && press.current;
                  cancelPress();
                  if (!source) return;
                  e.preventDefault();
                  // Open after release so the opening gesture cannot also
                  // dismiss the popup through the drawer's outside handler.
                  setTimeout(() => p.onContextMenu(source.x, source.y), 0);
                }}
                onTouchCancel={() => {
                  cancelPress();
                  held.current = false;
                }}
                onClickCapture={(e) => {
                  // Releasing a long press must not follow the thread link.
                  if (!held.current) return;
                  held.current = false;
                  e.preventDefault();
                  e.stopPropagation();
                }}
                onClick={(e) => {
                  if (mod(e) || e.shiftKey) {
                    e.preventDefault();
                    p.onPick(e.shiftKey);
                  } else clearSelection();
                }}
                onDoubleClick={() => p.onRename(t.title)}
                onContextMenu={(e) => {
                  e.preventDefault();
                  if (press.current) {
                    held.current = true;
                    return;
                  }
                  p.onContextMenu(e.clientX, e.clientY);
                }}
                aria-current={p.active ? "page" : undefined}
                // Room for the actions on hover, so the title truncates before them.
                style={{ "--row-actions": `${(p.draft ? 4 : 3) * 1.5 + 0.75}rem` } as CSSProperties}
                className={cn(
                  "flex h-9 max-md:min-h-11 max-md:pe-12 w-full select-none [-webkit-touch-callout:none] items-center gap-2 rounded-md pe-2.5 outline-none hover:bg-sidebar-row-hover focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring md:group-hover/sidebar-row:pe-(--row-actions) md:group-has-[:focus-visible]/sidebar-row:pe-(--row-actions)",
                  p.section === "settled" ? "ps-2.5" : "ps-9",
                  snoozing && "pe-(--row-actions)",
                  p.active && "bg-sidebar-row-active",
                  p.selected && "bg-sidebar-row-selected ring-1 ring-inset ring-primary/40",
                  p.draft && !p.active && "bg-warning/4 hover:bg-warning/8",
                )}
              />
            }
          >
            {p.draft && <SquarePenIcon role="img" aria-label="Unsent draft" className="size-3 shrink-0 text-warning-foreground" />}
            <span
              className={cn(
                "min-w-0 flex-1 truncate text-sm",
                p.active || status?.label === "Working" || t.unread
                  ? "font-medium text-foreground"
                  : "text-foreground/75 group-hover/sidebar-row:text-foreground",
                recede && "text-foreground/55",
              )}
            >
              {title}
            </span>
            {t.pinned && <PinIcon role="img" aria-label="Pinned" className="size-3 shrink-0 text-muted-foreground/65" />}
            <span
              className={cn(
                "flex min-w-8 shrink-0 items-center justify-end text-xs tabular-nums text-sidebar-muted-foreground group-hover/sidebar-row:hidden group-has-[:focus-visible]/sidebar-row:hidden",
                snoozing && "hidden",
              )}
            >
              {p.section === "snoozed" && t.snoozed_until ? (
                <span className="inline-flex items-center gap-1 text-info-foreground">
                  <AlarmClockIcon aria-hidden className="size-3" />
                  {wakeLabel(t.snoozed_until, p.now)}
                </span>
              ) : status && Icon ? (
                <span className={cn("inline-flex items-center gap-1 font-medium", status.tone)}>
                  <Icon aria-hidden className="size-3.5" />
                  {status.label}
                </span>
              ) : (
                shortAgo(rowTime(t, p.section), p.now)
              )}
            </span>
          </TooltipTrigger>
          <TooltipPopup side="right" className="max-w-80 text-left whitespace-normal">
            <HoverCard thread={t} status={status} now={p.now} />
          </TooltipPopup>
        </Tooltip>
      )}
      {p.renaming === null && (
        <span
          className={cn(
            "pointer-events-none absolute inset-y-0 right-1.5 hidden items-center opacity-0 has-[:focus-visible]:pointer-events-auto has-[:focus-visible]:opacity-100 group-hover/sidebar-row:pointer-events-auto group-hover/sidebar-row:opacity-100 md:flex",
            snoozing && "pointer-events-auto opacity-100",
          )}
        >
          {p.draft && (
            <RowButton label="Discard draft" onClick={p.onDiscardDraft}>
              <XIcon className="size-3.5" />
            </RowButton>
          )}
          {t.pinned ? (
            <RowButton label="Unpin thread" onClick={() => p.onAction("unpin")}>
              <PinOffIcon className="size-3" />
            </RowButton>
          ) : (
            <RowButton label="Pin thread" onClick={() => p.onAction("pin")}>
              <PinIcon className="size-3" />
            </RowButton>
          )}
          {p.section === "snoozed" ? (
            <RowButton label="Wake thread now" onClick={() => p.onAction("wake")}>
              <AlarmClockOffIcon className="size-3" />
            </RowButton>
          ) : (
            <SnoozeButton onSnooze={p.onSnooze} onOpenChange={setSnoozing} />
          )}
          {p.section === "settled" ? (
            <RowButton label="Un-settle thread" onClick={() => p.onAction("unsettle")}>
              <Undo2Icon className="size-3.5" />
            </RowButton>
          ) : (
            <RowButton label="Settle thread" onClick={() => p.onAction("settle")}>
              <CheckIcon className="size-3" />
            </RowButton>
          )}
        </span>
      )}
      {p.renaming === null && <Button
        variant="ghost-muted"
        size="icon-sm"
        className="absolute top-0 right-0 md:hidden"
        aria-label={`Actions for ${title}`}
        onClick={(event) => {
          const rect = event.currentTarget.getBoundingClientRect();
          p.onContextMenu(rect.right, rect.bottom);
        }}
      ><EllipsisIcon /></Button>}
    </li>
  );
}

/** What a row's hover card says of it (T3 Code's ThreadHoverCard). */
function HoverCard({ thread: t, status, now }: { thread: Thread; status: RowStatus | null; now: number }) {
  return (
    <div className="flex min-w-0 max-w-80 flex-col gap-2 px-1 py-1.5">
      <div className="min-w-0 truncate text-xs leading-tight font-medium text-foreground">{t.title || "Untitled"}</div>
      <div className="grid gap-1 ps-0.5 text-xs text-muted-foreground">
        {status && <span className={status.tone}>{status.label}</span>}
        <span>Last activity {shortAgo(t.last_activity_at, now)} ago</span>
        <span>Started {shortAgo(t.created_at, now)} ago</span>
        {t.model && <span>{t.model}</span>}
        {t.snoozed_until && Date.parse(t.snoozed_until) > now && <span>Snoozed until {new Date(t.snoozed_until).toLocaleString()}</span>}
      </div>
    </div>
  );
}

/** One run of `text`, with each `query` in it marked (T3 Code's HighlightedSearchText). */
function Highlighted({ text, query }: { text: string; query: string }) {
  const at = findOccurrences(text, query);
  if (!at.length) return text;
  const parts: ReactNode[] = [];
  let from = 0;
  for (const i of at) {
    parts.push(text.slice(from, i), <mark key={i} className="bg-transparent font-semibold text-foreground">{text.slice(i, i + query.length)}</mark>);
    from = i + query.length;
  }
  parts.push(text.slice(from));
  return parts;
}

/** The open project's threads whose titles or messages have the words (T3 Code's sidebar search), from apid. */
function SearchResults({ project, query, onClose }: { project: Project; query: string; onClose(): void }) {
  const threads = useQuery(threadsQuery(project.id)).data ?? [];
  const [q, setQ] = useState(query);
  useEffect(() => {
    const id = setTimeout(() => setQ(query), 200);
    return () => clearTimeout(id);
  }, [query]);
  const matches = useQuery({
    queryKey: ["thread-search", project.id, q],
    queryFn: () => call(api.GET("/v1/threads/search", { params: { query: { project: project.id, q } } })),
    enabled: q.length >= 2,
    staleTime: 10_000,
  });
  const now = Date.now();
  const byId = new Map(threads.map((t) => [t.id, t]));
  // Titles first from the list at hand; then what apid found.
  const local: ThreadMatch[] = threads
    .filter((t) => findOccurrences(t.title, query).length > 0)
    .map((t) => ({ thread: t.id, title: true, entry: null, role: null, excerpt: null }));
  const found = new Map<string, ThreadMatch>();
  for (const m of [...local, ...(matches.data ?? [])]) {
    const had = found.get(m.thread);
    if (!had || (!had.excerpt && m.excerpt)) found.set(m.thread, { ...m, title: !!had?.title || m.title });
  }
  const rows = [...found.values()].filter((m) => byId.has(m.thread));
  return (
    <div role="region" aria-label="Thread search results" className="pt-1">
      {rows.length === 0 ? (
        <p className="px-2.5 py-1 text-xs text-sidebar-muted-foreground">{matches.isFetching || q !== query ? "Searching…" : "No threads found"}</p>
      ) : (
        <ul className="space-y-0.5">
          {rows.map((m) => {
            const t = byId.get(m.thread)!;
            return (
              <li key={m.thread}>
                <Link
                  to="/projects/$projectId/threads/$threadId"
                  params={{ projectId: project.id, threadId: t.id }}
                  onClick={() => {
                    if (m.entry != null) requestFind(query, t.id);
                    onClose();
                  }}
                  className="flex w-full flex-col justify-center gap-0.5 rounded-md px-2.5 py-1.5 outline-none hover:bg-sidebar-row-hover focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
                >
                  <span className="flex min-w-0 items-center gap-2">
                    <span className="min-w-0 flex-1 truncate text-sm text-foreground">
                      <Highlighted text={t.title || "Untitled"} query={query} />
                    </span>
                    <span className="w-8 shrink-0 text-right text-xs tabular-nums text-sidebar-muted-foreground">{shortAgo(t.last_activity_at, now)}</span>
                  </span>
                  {m.excerpt && (
                    <span className="truncate text-xs text-muted-foreground/85">
                      <span className={m.role === "user" ? "text-info-foreground" : "text-success-foreground"}>{m.role === "user" ? "You:" : "Agent:"}</span>{" "}
                      <Highlighted text={m.excerpt} query={query} />
                    </span>
                  )}
                </Link>
              </li>
            );
          })}
        </ul>
      )}
    </div>
  );
}

/** The project's machines, but not those of threads you've settled (or that are archived): they're on the Machines page. */
function Machines({ project, threads, now, days }: { project: Project; threads: Thread[] | undefined; now: number; days: number | null }) {
  const machines = useQuery(machinesQuery({ project: project.id }));
  const { shown: list, settled } = sidebarMachines(machines.data ?? [], threads, now, days);
  const inspect = useUi((s) => s.inspect);
  if (list.length === 0 && settled.length === 0) return null;
  return (
    <section className="mt-4">
      <div className="flex h-7 items-center px-2.5 text-xs font-medium text-sidebar-muted-foreground">
        <Link to="/machines" search={{ project: project.id }} className="hover:text-foreground">
          Machines
        </Link>
        <span className="ml-auto tabular-nums">{list.length}</span>
      </div>
      <ul className="space-y-0.5">
        {list.map((m) => (
          <li key={m.id}>
            <button type="button" onClick={() => inspect("machine", m.id)} className={cn(row, "h-8 text-foreground/75 hover:text-foreground")}>
              <HexagonIcon className="size-4 shrink-0 text-machine" />
              <span className="min-w-0 flex-1 truncate font-mono text-xs">{m.name}</span>
              <MachineDot state={m.state} />
            </button>
          </li>
        ))}
        {settled.length > 0 && (
          <li>
            <Link to="/machines" search={{ project: project.id }} className={cn(row, "h-7 text-xs text-sidebar-muted-foreground hover:text-foreground")}>
              {settled.length} on settled threads
            </Link>
          </li>
        )}
      </ul>
    </section>
  );
}

/** Opens the add-project dialog (T3 Code's add-project command), as the palette and the empty state do. */
/** The org you're in, the others you can switch to, and a new one (§18.8). */
function OrgMenu() {
  const { org, orgs } = useCurrent();
  const navigate = useNavigate();
  const setOrg = useUi((s) => s.setOrg);
  return (
    <Menu>
      <MenuTrigger
        render={
          <button
            type="button"
            aria-label={`Org: ${org?.name ?? "none"}`}
            className="flex h-7 max-md:h-11 min-w-0 flex-1 items-center gap-1 rounded-(--control-radius) px-1.5 text-start text-sm font-semibold outline-none hover:bg-sidebar-row-hover focus-visible:ring-2 focus-visible:ring-ring"
          />
        }
      >
        <span className="min-w-0 truncate">{org?.name ?? "Anastro"}</span>
        <ChevronDownIcon className="size-3.5 shrink-0 text-sidebar-muted-foreground" />
      </MenuTrigger>
      <MenuPopup align="start" className="min-w-56">
        <MenuGroup>
          <MenuGroupLabel>Orgs</MenuGroupLabel>
          <MenuRadioGroup
            value={org?.id ?? ""}
            onValueChange={(id: string) => {
              if (id === org?.id) return;
              // Leave the old org's project first, or the URL would pick its org again.
              void navigate({ to: "/" }).then(() => setOrg(id));
            }}
          >
            {orgs.map((o) => (
              <MenuRadioItem key={o.id} value={o.id}>
                <span className="flex items-center gap-2">
                  <span className="min-w-0 flex-1 truncate">{o.name}</span>
                  {o.personal && <span className="text-xs text-muted-foreground">personal</span>}
                  <MenuRadioItemIndicator />
                </span>
              </MenuRadioItem>
            ))}
          </MenuRadioGroup>
        </MenuGroup>
        <MenuSeparator />
        <MenuItem onClick={openNewOrg}>
          <PlusIcon />
          New org
        </MenuItem>
        <MenuItem onClick={() => void navigate({ to: "/settings/org" })}>
          <SettingsIcon />
          Org settings
        </MenuItem>
      </MenuPopup>
    </Menu>
  );
}

function NewProject() {
  return (
    <Tooltip>
      <TooltipTrigger render={<Button variant="ghost-muted" size="icon-micro" aria-label="New project" onClick={openAddProject} />}>
        <PlusIcon />
      </TooltipTrigger>
      <TooltipPopup>New project</TooltipPopup>
    </Tooltip>
  );
}

function ThemeToggle() {
  const theme = useUi((s) => s.theme);
  useEffect(() => {
    document.documentElement.classList.toggle("dark", theme === "dark");
  }, [theme]);
  return (
    <Tooltip>
      <TooltipTrigger
        render={
          <Button
            variant="ghost"
            size="icon-xs"
            aria-label={theme === "dark" ? "Light mode" : "Dark mode"}
            onClick={() => updateSettings({ appearance: theme === "dark" ? "light" : "dark" })}
          />
        }
      >
        {theme === "dark" ? <SunIcon /> : <MoonIcon />}
      </TooltipTrigger>
      <TooltipPopup>{theme === "dark" ? "Light mode" : "Dark mode"}</TooltipPopup>
    </Tooltip>
  );
}

function Me() {
  const me = useQuery(whoamiQuery).data;
  const qc = useQueryClient();
  const navigate = useNavigate();
  const signOut = useMutation({
    // The local UI proxy (`anastroctl ui`, the desktop app) ends this
    // browser's turn; it isn't an API operation.
    mutationFn: async () => {
      await fetch("/v1/auth/sign-out", { method: "POST" });
    },
    onSettled: () => {
      clearSensitiveAccountState();
      qc.clear();
      void navigate({ to: "/sign-in" });
    },
  });
  if (me?.kind !== "user") return null;
  return (
    <div className="flex items-center gap-2 text-xs">
      <span className="flex size-5 shrink-0 items-center justify-center rounded-full bg-sidebar-control-surface text-2xs font-semibold uppercase">
        {me.name.slice(0, 1)}
      </span>
      <span className="min-w-0 flex-1 truncate">{me.name}</span>
      {/* The desktop app is signed in as its device: nothing to sign out of. */}
      {!desktop && <Tooltip>
        <TooltipTrigger render={<Button variant="ghost-muted" size="icon-micro" aria-label="Sign out" onClick={() => signOut.mutate()} />}>
          <LogOutIcon />
        </TooltipTrigger>
        <TooltipPopup>Sign out</TooltipPopup>
      </Tooltip>}
    </div>
  );
}
