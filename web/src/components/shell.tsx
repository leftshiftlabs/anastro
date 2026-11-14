import { useQueryClient } from "@tanstack/react-query";
import { Outlet, useNavigate, useParams, useRouterState } from "@tanstack/react-router";
import { PanelLeftIcon, SquarePenIcon } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { threadQuery, threadsQuery } from "@/api/queries";
import type { Thread } from "@/api/types";
import { useSidebarProject, useTrackLastProject } from "@/lib/org";
import { useApplyAppearance } from "@/lib/appearance";
import { useCompact, useMediaQuery, useNavDrawer } from "@/lib/compact";
import { matches, shortcutLabel } from "@/lib/keybindings";
import { useWorkspaceFocus, workspaceArea } from "@/lib/workspace-focus";
import { useUi } from "@/lib/store";
import { clearSensitiveAccountState } from "@/lib/account-storage";
import { undoLatest, useThreadSelection } from "@/lib/thread-actions";
import { settled } from "@/lib/thread-list";
import { cn } from "@/lib/utils";
import { AddProjectHost } from "./add-project";
import { NewOrgHost } from "./new-org";
import { CommandPalette } from "./command-palette";
import { FileSearch } from "./file-search";
import { CustomSnoozeHost } from "./custom-snooze";
import { DesktopLinks } from "./desktop-links";
import { Inspector, useInspectorShortcuts } from "./inspector";
import { Notices, notify } from "./notices";
import { Sidebar } from "./sidebar";
import { StepUpPrompt } from "./step-up";
import { TerminalDrawer } from "./terminal-drawer";
import { useThreadActions } from "./thread-menu";
import { ThreadNotifications } from "./thread-notifications";
import { Button } from "./ui/button";
import { Sheet, SheetPopup } from "./ui/sheet";
import { ToastProvider } from "./ui/toast";
import { Tooltip, TooltipPopup, TooltipProvider, TooltipTrigger } from "./ui/tooltip";

const editable = (t: EventTarget | null) => t instanceof Element && !!t.closest("input, textarea, select, [contenteditable], [data-terminal-id]");

/**
 * T3 Code's sidebar.toggle (mod+B), thread.undo (mod+Z outside text fields),
 * and thread.pin and thread.settle (mod+Shift+P and S) on the threads picked
 * in the sidebar, or the one on screen; and usage.open (mod+U).
 */
function useThreadShortcuts() {
  const qc = useQueryClient();
  const navigate = useNavigate();
  const { threadId } = useParams({ strict: false }) as { threadId?: string };
  const { change } = useThreadActions();
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.repeat) return;
      if (matches("sidebar.toggle", e)) {
        e.preventDefault();
        useUi.getState().toggleSidebar();
        return;
      }
      if (matches("usage.open", e)) {
        e.preventDefault();
        void navigate({ to: "/settings/usage" });
        return;
      }
      if (matches("thread.undo", e)) {
        if (!editable(e.target) && undoLatest()) e.preventDefault();
        return;
      }
      const pin = matches("thread.pin", e);
      if ((!pin && !matches("thread.settle", e)) || (e.target instanceof Element && e.target.closest("[data-terminal-id]"))) return;
      const current = threadId ? qc.getQueryData(threadQuery(threadId).queryKey)?.thread : undefined;
      const all = current ? (qc.getQueryData(threadsQuery(current.project).queryKey) ?? []) : qc.getQueriesData<Thread[]>({ queryKey: ["threads"] }).flatMap(([, l]) => l ?? []);
      const picked = useThreadSelection.getState().ids;
      const threads = picked.length ? all.filter((t) => picked.includes(t.id)) : all.filter((t) => t.id === threadId);
      if (!threads.length) return;
      e.preventDefault();
      if (pin) void change(threads, { pinned: !threads.every((t) => t.pinned) });
      else {
        const days = useUi.getState().autoSettleDays;
        void change(threads, { settled: !threads.every((t) => settled(t, Date.now(), days)) });
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [qc, threadId, change, navigate]);
}

/** The sidebar, hidden: a rail to bring it back, and a new thread. */
function SidebarRail() {
  const navigate = useNavigate();
  const project = useSidebarProject();
  return (
    <div className="flex h-full w-10 shrink-0 flex-col items-center gap-1 border-r bg-sidebar py-2">
      <Tooltip>
        <TooltipTrigger
          render={<Button variant="ghost" size="icon-xs" aria-label="Show the sidebar" onClick={() => useUi.getState().setSidebar({ open: true })} />}
        >
          <PanelLeftIcon />
        </TooltipTrigger>
        <TooltipPopup side="right">Show the sidebar ({shortcutLabel("sidebar.toggle")})</TooltipPopup>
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
          <TooltipPopup side="right">New thread ({shortcutLabel("chat.new")})</TooltipPopup>
        </Tooltip>
      )}
    </div>
  );
}

/** An OIDC link or re-authentication that failed comes back with `auth_error`. */
function useAuthError() {
  const qc = useQueryClient();
  useEffect(() => {
    const url = new URL(window.location.href);
    const error = url.searchParams.get("auth_error");
    if (!error) return;
    clearSensitiveAccountState();
    qc.clear();
    notify(error);
    url.searchParams.delete("auth_error");
    window.history.replaceState(window.history.state, "", url);
  }, [qc]);
}

const MIN_PANEL = 360;
const MIN_CHAT = 360;
// T3 Code's rightPanelLayout.ts: at this width or less, the panel slides over the chat.
const SHEET_MEDIA_QUERY = "(max-width: 980px)";

// Three-panel layout (§15.2): navigation, conversation, inspector.
export function Shell() {
  useAuthError();
  useInspectorShortcuts();
  useApplyAppearance();
  useWorkspaceFocus();
  useThreadShortcuts();
  useTrackLastProject();
  const sidebar = useUi((s) => s.sidebar.open);
  const panel = useUi((s) => s.panel);
  const chatWidth = useUi((s) => s.chatWidth);
  const sheet = useMediaQuery(SHEET_MEDIA_QUERY);
  const compact = useCompact();
  useCompactPanels(compact);
  // Maximized, the panel takes the chat's room (T3 Code's ChatView); a sheet can't be.
  const maximized = panel.open && !!panel.maximized && !sheet;
  return (
    <TooltipProvider delay={400}>
      <ToastProvider>
        <div className="flex h-dvh pt-[env(safe-area-inset-top)] pr-[env(safe-area-inset-right)] pb-[env(safe-area-inset-bottom)] pl-[env(safe-area-inset-left)] text-sm">
          {compact ? <NavDrawer /> : sidebar ? <Sidebar /> : <SidebarRail />}
          <main
            className={cn("flex min-h-0 min-w-0 flex-col overflow-x-hidden bg-background md:*:min-w-md", maximized ? "w-0 flex-none" : "flex-1")}
            data-chat-column-maximized-away={maximized}
            data-chat-width={chatWidth}
            {...workspaceArea("chat", 1)}
          >
            <Outlet />
            <TerminalDrawer />
          </main>
          {sheet ? <RightPanelSheet open={panel.open} /> : panel.open && <RightPanel width={panel.width} maximized={maximized} />}
          <Notices />
          <StepUpPrompt />
          <CommandPalette />
          <FileSearch />
          <AddProjectHost />
          <NewOrgHost />
          <CustomSnoozeHost />
          <ThreadNotifications />
          <DesktopLinks />
        </div>
      </ToastProvider>
    </TooltipProvider>
  );
}

/** On a phone the inspector starts closed, and the drawer closes once a link in it is followed. */
function useCompactPanels(compact: boolean) {
  const path = useRouterState({ select: (s) => s.location.pathname });
  useEffect(() => {
    if (compact) useUi.getState().setPanel({ open: false });
  }, [compact]);
  useEffect(() => {
    useNavDrawer.getState().setOpen(false);
  }, [path]);
}

/** The sidebar on a phone: over the chat from the left. */
function NavDrawer() {
  const open = useNavDrawer((s) => s.open);
  const setOpen = useNavDrawer((s) => s.setOpen);
  return (
    <Sheet open={open} onOpenChange={setOpen}>
      <SheetPopup side="left" aria-label="Navigation" className="w-[min(92vw,22rem)] bg-sidebar">
        <Sidebar drawer />
      </SheetPopup>
    </Sheet>
  );
}

/** The inspector on a narrow screen: over the chat from the right, closed by a click outside or Escape (T3 Code's RightPanelSheet). */
function RightPanelSheet({ open }: { open: boolean }) {
  const setPanel = useUi((s) => s.setPanel);
  return (
    <Sheet open={open} onOpenChange={(o) => !o && setPanel({ open: false })}>
      <SheetPopup
        side="right"
        aria-label="Inspector"
        {...workspaceArea("panel", 2)}
        data-preview-panel-mode="sheet"
        className="w-[min(42vw,28rem)] min-w-80 max-w-[28rem] max-md:w-full max-md:min-w-0 max-md:max-w-none"
      >
        <Inspector sheet />
      </SheetPopup>
    </Sheet>
  );
}

/** The inspector, resizable from its left edge; its width is kept per thread once a drag ends. */
function RightPanel({ width, maximized }: { width: number; maximized: boolean }) {
  const setPanel = useUi((s) => s.setPanel);
  const [drag, setDrag] = useState<number | null>(null);
  const start = useRef<{ x: number; width: number } | null>(null);
  const left = () => {
    const { sidebar } = useUi.getState();
    return sidebar.open ? sidebar.width : 40;
  };
  const max = () => Math.max(MIN_PANEL, Math.min(window.innerWidth * 0.7, window.innerWidth - left() - MIN_CHAT));
  const dragging = drag !== null;
  const end = () => {
    if (!start.current) return;
    start.current = null;
    if (drag !== null) setPanel({ width: drag });
    setDrag(null);
  };
  return (
    <aside
      className={cn("relative flex h-full min-w-0 flex-col border-l bg-background", maximized ? "flex-1" : "shrink-0")}
      style={maximized ? undefined : { width: Math.min(drag ?? width, max()) }}
      aria-label="Inspector"
      {...workspaceArea("panel", 2)}
      data-preview-panel-mode="inline"
      data-preview-panel-maximized={maximized}
    >
      {!maximized && (
        <div
          role="separator"
          aria-orientation="vertical"
          aria-label="Resize the panel"
          className="group absolute inset-y-0 -left-1 z-10 w-2 cursor-col-resize"
          onPointerDown={(e) => {
            e.currentTarget.setPointerCapture(e.pointerId);
            start.current = { x: e.clientX, width: Math.min(width, max()) };
            setDrag(start.current.width);
          }}
          onPointerMove={(e) => {
            if (!start.current) return;
            const next = start.current.width + (start.current.x - e.clientX);
            setDrag(Math.round(Math.max(MIN_PANEL, Math.min(next, max()))));
          }}
          onPointerUp={end}
          onPointerCancel={end}
          onLostPointerCapture={end}
        >
          <span
            className={cn(
              "absolute inset-y-0 left-1 w-px transition-colors group-hover:bg-border",
              dragging && "bg-primary/60 group-hover:bg-primary/60",
            )}
          />
        </div>
      )}
      <Inspector />
    </aside>
  );
}
