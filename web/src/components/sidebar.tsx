import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate, useParams } from "@tanstack/react-router";
import {
  ArchiveIcon,
  ChevronRightIcon,
  FolderIcon,
  HashIcon,
  HexagonIcon,
  LogOutIcon,
  MoonIcon,
  PlusIcon,
  ServerIcon,
  SettingsIcon,
  SquarePenIcon,
  SunIcon,
  Trash2Icon,
} from "lucide-react";
import { useEffect, useState } from "react";
import { api, call, errorMessage } from "@/api/client";
import { machinesQuery, threadsQuery, whoamiQuery } from "@/api/queries";
import type { Project, Thread } from "@/api/types";
import { MENTION_TYPE } from "@/lib/chat-context";
import { threadMention, threadUrl } from "@/lib/composer-menu";
import { ago } from "@/lib/format";
import { useCurrent } from "@/lib/org";
import { isNewThread, mod, NEW_THREAD_SHORTCUT } from "@/lib/shortcuts";
import { useUi } from "@/lib/store";
import { cn } from "@/lib/utils";
import { openCommandPalette } from "./command-palette";
import { ConfirmDialog } from "./confirm";
import { DeleteThreadDialog } from "./delete-thread";
import { notify } from "./notices";
import { MachineDot } from "./state";
import { StatusBadge } from "./status-badge";
import { Button } from "./ui/button";
import { Menu, MenuItem, MenuPopup, MenuSeparator } from "./ui/menu";
import { Rows } from "./ui/skeleton";
import { showCopiedNotice } from "./ui/toast";
import { Tooltip, TooltipPopup, TooltipTrigger } from "./ui/tooltip";

const row =
  "flex w-full cursor-pointer items-center gap-2.5 rounded-(--control-radius) px-2.5 text-left outline-none hover:bg-sidebar-row-hover focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring";

/** Projects, threads and machines on the left (§15.2), in T3 Code's sidebar. */
export function Sidebar() {
  const { org, orgs, project, projects } = useCurrent();
  const navigate = useNavigate();
  const setOrg = useUi((s) => s.setOrg);

  // A new thread: in the one project, else pick where in the palette (T3 Code's chat.new).
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.repeat || !isNewThread(e)) return;
      if (e.target instanceof Element && e.target.closest(".xterm, [data-command-palette]")) return;
      if (projects.length === 0) return;
      e.preventDefault();
      e.stopPropagation();
      if (projects.length > 1) openCommandPalette("action:new-thread-in");
      else void navigate({ to: "/projects/$projectId", params: { projectId: projects[0].id } });
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [projects, navigate]);

  return (
    <aside className="flex h-full w-64 shrink-0 flex-col border-r bg-sidebar text-sidebar-foreground" aria-label="Navigation">
      <div className="flex h-(--workspace-topbar-height) shrink-0 items-center gap-2 px-3">
        {orgs.length > 1 ? (
          <select
            aria-label="Org"
            value={org?.id ?? ""}
            onChange={(e) => {
              // Leave the old org's project first, or the URL would pick its org again.
              const id = e.target.value;
              void navigate({ to: "/" }).then(() => setOrg(id));
            }}
            className="h-7 min-w-0 flex-1 truncate rounded-(--control-radius) bg-transparent px-1.5 text-sm font-semibold outline-none hover:bg-sidebar-row-hover"
          >
            {orgs.map((o) => (
              <option key={o.id} value={o.id}>
                {o.name}
                {o.personal ? " (personal)" : ""}
              </option>
            ))}
          </select>
        ) : (
          <span className="min-w-0 flex-1 truncate px-1.5 text-sm font-semibold">{org?.name ?? "Anastro"}</span>
        )}
        <ThemeToggle />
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
            <TooltipPopup>New thread ({NEW_THREAD_SHORTCUT})</TooltipPopup>
          </Tooltip>
        )}
      </div>
      <nav className="min-h-0 flex-1 overflow-y-auto px-2 pb-2">
        <div className="relative flex h-7 items-center justify-between px-2.5 text-xs font-medium text-sidebar-muted-foreground">
          <span>Projects</span>
          {org && <NewProject org={org.id} />}
        </div>
        <ul className="space-y-0.5">
          {projects.map((p) => (
            <ProjectFolder key={p.id} project={p} open={p.id === project?.id} />
          ))}
          {projects.length === 0 && (
            <li className="px-2.5 py-1 text-xs text-sidebar-muted-foreground">Create a project to start a thread.</li>
          )}
        </ul>
        {project && <Machines project={project} />}
      </nav>
      <div className="space-y-0.5 border-t px-2 py-2">
        <Link to="/machines" className={cn(row, "h-8 text-sidebar-muted-foreground hover:text-foreground")} activeProps={{ className: "bg-sidebar-row-active text-foreground" }}>
          <HexagonIcon className="size-4" /> Machines
        </Link>
        <Link to="/fleet" className={cn(row, "h-8 text-sidebar-muted-foreground hover:text-foreground")} activeProps={{ className: "bg-sidebar-row-active text-foreground" }}>
          <ServerIcon className="size-4" /> Fleet
        </Link>
        <Link to="/settings" className={cn(row, "h-8 text-sidebar-muted-foreground hover:text-foreground")} activeProps={{ className: "bg-sidebar-row-active text-foreground" }}>
          <SettingsIcon className="size-4" /> Settings
        </Link>
        <div className="space-y-1.5 px-2.5 pt-2">
          <Me />
          <StatusBadge />
        </div>
      </div>
    </aside>
  );
}

function ProjectFolder({ project, open }: { project: Project; open: boolean }) {
  return (
    <li className="list-none">
      <Link to="/projects/$projectId" params={{ projectId: project.id }} className={cn(row, "group h-8")}>
        <ChevronRightIcon
          className={cn("size-3.5 shrink-0 text-sidebar-muted-foreground transition-transform duration-150", open && "rotate-90")}
        />
        <FolderIcon className="size-4 shrink-0 text-sidebar-muted-foreground" />
        <span className="min-w-0 flex-1 truncate text-sm font-medium text-sidebar-foreground/90">{project.name}</span>
      </Link>
      {open && <Threads project={project} />}
    </li>
  );
}

const statusDot: Partial<Record<Thread["status"], string>> = {
  running: "bg-primary animate-status-pulse",
  starting: "bg-primary animate-status-pulse",
  waiting: "bg-warning",
  failed: "bg-destructive",
};

function Threads({ project }: { project: Project }) {
  const threads = useQuery(threadsQuery(project.id));
  const { threadId } = useParams({ strict: false }) as { threadId?: string };
  const navigate = useNavigate();
  const qc = useQueryClient();
  const list = threads.data ?? [];
  // A row's context menu (T3 Code's thread actions), where it was opened.
  const [menu, setMenu] = useState<{ thread: Thread; x: number; y: number } | null>(null);
  const [menuOpen, setMenuOpen] = useState(false);
  const [archiving, setArchiving] = useState<Thread | null>(null);
  const [deleting, setDeleting] = useState<Thread | null>(null);
  const [deleteOpen, setDeleteOpen] = useState(false);
  const archive = useMutation({
    mutationFn: (t: Thread) => call(api.POST("/v1/threads/{id}/archive", { params: { path: { id: t.id } } })),
    onSuccess: (d) => {
      qc.setQueryData(["thread", d.thread.id], d);
      void qc.invalidateQueries({ queryKey: ["threads"] });
    },
    onError: (e) => notify(`Failed to archive thread: ${errorMessage(e)}`),
  });
  const anchor = menu && {
    getBoundingClientRect: () => ({ x: menu.x, y: menu.y, left: menu.x, top: menu.y, right: menu.x, bottom: menu.y, width: 0, height: 0, toJSON: () => ({}) }),
  };
  const run = (fn: (t: Thread) => void) => () => {
    setMenuOpen(false);
    if (menu) fn(menu.thread);
  };

  // j / k move between the project's threads (§15.1), unless you're typing; mod+Shift+[ and ] from anywhere (T3 Code's thread.previous and thread.next).
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const t = e.target as HTMLElement;
      if (mod(e) && e.shiftKey && !e.altKey && (e.code === "BracketLeft" || e.code === "BracketRight")) {
        if (e.defaultPrevented || document.querySelector("[data-command-palette]")) return;
        const i = list.findIndex((x) => x.id === threadId);
        const previous = e.code === "BracketLeft";
        const next = i < 0 ? (previous ? list[list.length - 1] : list[0]) : list[previous ? i - 1 : i + 1];
        if (!next) return;
        e.preventDefault();
        e.stopPropagation();
        void navigate({ to: "/projects/$projectId/threads/$threadId", params: { projectId: project.id, threadId: next.id } });
        return;
      }
      if (e.metaKey || e.ctrlKey || e.altKey || t.closest("input, textarea, select, [contenteditable], .xterm")) return;
      if (e.key !== "j" && e.key !== "k") return;
      const i = list.findIndex((x) => x.id === threadId);
      const next = list[e.key === "j" ? i + 1 : i <= 0 ? 0 : i - 1];
      if (next) void navigate({ to: "/projects/$projectId/threads/$threadId", params: { projectId: project.id, threadId: next.id } });
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [list, threadId, navigate, project.id]);

  if (threads.isPending)
    return (
      <div className="py-1 ps-9 pe-2">
        <Rows n={2} />
      </div>
    );
  if (threads.isError) return <p className="ps-9 text-xs text-sidebar-muted-foreground">{threads.error.message}</p>;
  return (
    <ul className="mt-0.5 space-y-0.5">
      {list.map((t) => {
        const active = t.id === threadId;
        const dot = statusDot[t.status];
        return (
          <li key={t.id}>
            <Link
              to="/projects/$projectId/threads/$threadId"
              params={{ projectId: project.id, threadId: t.id }}
              // Dragged into a chat, a mention of it (T3 Code's thread drop).
              onDragStart={(e) => {
                e.dataTransfer.setData(MENTION_TYPE, threadMention(t.title || "Untitled", threadUrl(window.location.origin, project.id, t.id)));
                e.dataTransfer.effectAllowed = "all";
              }}
              onContextMenu={(e) => {
                e.preventDefault();
                setMenu({ thread: t, x: e.clientX, y: e.clientY });
                setMenuOpen(true);
              }}
              className={cn(
                "group/sidebar-row flex h-9 w-full items-center gap-2 rounded-md ps-9 pe-2.5 outline-none hover:bg-sidebar-row-hover focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring",
                active && "bg-sidebar-row-active",
              )}
            >
              <span
                className={cn(
                  "min-w-0 flex-1 truncate text-sm",
                  active || t.status === "running" ? "font-medium text-foreground" : "text-foreground/75 group-hover/sidebar-row:text-foreground",
                )}
              >
                {t.title || "Untitled"}
              </span>
              {dot ? (
                <span role="img" aria-label={t.status} className={cn("size-1.5 shrink-0 rounded-full", dot)} />
              ) : (
                <span className="shrink-0 text-xs tabular-nums text-sidebar-muted-foreground">{ago(t.created_at)}</span>
              )}
            </Link>
          </li>
        );
      })}
      {list.length === 0 && <li className="py-1 ps-9 text-xs text-sidebar-muted-foreground">No threads yet</li>}
      <Menu open={menuOpen && !!menu} onOpenChange={setMenuOpen}>
        <MenuPopup anchor={anchor ?? undefined} align="start" side="bottom" sideOffset={2}>
          <MenuItem
            onClick={run((t) =>
              void (navigator.clipboard?.writeText(t.id) ?? Promise.reject(new Error("The clipboard isn't available.")))
                .then(() => showCopiedNotice("Thread ID copied", t.id))
                .catch((e: Error) => notify(`Copying the thread ID: ${e.message}`)),
            )}
          >
            <HashIcon /> Copy thread ID
          </MenuItem>
          <MenuSeparator />
          {menu?.thread.status !== "archived" && (
            <MenuItem disabled={menu?.thread.status === "running" || menu?.thread.status === "waiting"} onClick={run(setArchiving)}>
              <ArchiveIcon /> Archive thread
            </MenuItem>
          )}
          <MenuItem
            variant="destructive"
            onClick={run((t) => {
              setDeleting(t);
              setDeleteOpen(true);
            })}
          >
            <Trash2Icon /> Delete thread
          </MenuItem>
        </MenuPopup>
      </Menu>
      <ConfirmDialog
        open={!!archiving}
        onOpenChange={(o) => !o && setArchiving(null)}
        title="Archive this thread?"
        description="Its machines are detached and stopped."
        action="Archive"
        onConfirm={() => archiving && archive.mutate(archiving)}
      />
      {deleting && <DeleteThreadDialog thread={deleting} open={deleteOpen} onOpenChange={setDeleteOpen} />}
    </ul>
  );
}

function Machines({ project }: { project: Project }) {
  const machines = useQuery(machinesQuery({ project: project.id }));
  const list = (machines.data ?? []).filter((m) => m.state !== "destroyed");
  const inspect = useUi((s) => s.inspect);
  if (list.length === 0) return null;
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
              <HexagonIcon className="size-4 shrink-0 text-sidebar-muted-foreground" />
              <span className="min-w-0 flex-1 truncate font-mono text-xs">{m.name}</span>
              <MachineDot state={m.state} />
            </button>
          </li>
        ))}
      </ul>
    </section>
  );
}

function NewProject({ org }: { org: string }) {
  const [name, setName] = useState<string | undefined>();
  const qc = useQueryClient();
  const navigate = useNavigate();
  const create = useMutation({
    mutationFn: (name: string) => call(api.POST("/v1/projects", { body: { org, name } })),
    onSuccess: (p) => {
      setName(undefined);
      void qc.invalidateQueries({ queryKey: ["projects"] });
      void navigate({ to: "/projects/$projectId", params: { projectId: p.id } });
    },
  });
  if (name === undefined)
    return (
      <Tooltip>
        <TooltipTrigger render={<Button variant="ghost-muted" size="icon-micro" aria-label="New project" onClick={() => setName("")} />}>
          <PlusIcon />
        </TooltipTrigger>
        <TooltipPopup>New project</TooltipPopup>
      </Tooltip>
    );
  return (
    <form
      className="absolute inset-x-0 top-8 z-10 space-y-1 rounded-lg border bg-popover p-2 shadow-lg"
      onSubmit={(e) => {
        e.preventDefault();
        create.mutate(name.trim());
      }}
    >
      <input
        autoFocus
        aria-label="Project name"
        placeholder="project-name"
        value={name}
        onChange={(e) => setName(e.target.value)}
        onKeyDown={(e) => e.key === "Escape" && setName(undefined)}
        onBlur={() => !name && setName(undefined)}
        className="h-8 w-full rounded-md border border-input bg-background px-2 font-mono text-xs text-foreground outline-none focus:border-ring"
      />
      {create.isError && <p className="text-xs text-destructive-foreground">{errorMessage(create.error)}</p>}
    </form>
  );
}

function ThemeToggle() {
  const { theme, setTheme } = useUi();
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
            onClick={() => setTheme(theme === "dark" ? "light" : "dark")}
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
    mutationFn: () => call(api.POST("/v1/auth/sign-out")),
    onSettled: () => {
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
      <Tooltip>
        <TooltipTrigger render={<Button variant="ghost-muted" size="icon-micro" aria-label="Sign out" onClick={() => signOut.mutate()} />}>
          <LogOutIcon />
        </TooltipTrigger>
        <TooltipPopup>Sign out</TooltipPopup>
      </Tooltip>
    </div>
  );
}
