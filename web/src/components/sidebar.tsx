import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate, useParams } from "@tanstack/react-router";
import { Hexagon, LogOut, Moon, Plus, Sun } from "lucide-react";
import { useEffect, useState } from "react";
import { api, call, errorMessage } from "@/api/client";
import { machinesQuery, threadsQuery, whoamiQuery } from "@/api/queries";
import type { Project } from "@/api/types";
import { useCurrent } from "@/lib/org";
import { useUi } from "@/lib/store";
import { cn } from "@/lib/utils";
import { MachineDot, ThreadDot } from "./state";
import { StatusBadge } from "./status-badge";
import { Rows } from "./ui/skeleton";

/** Projects, threads and machines on the left (§15.2). */
export function Sidebar() {
  const { org, orgs, project, projects } = useCurrent();
  const navigate = useNavigate();
  const setOrg = useUi((s) => s.setOrg);
  return (
    <aside className="flex min-h-0 flex-col border-r bg-panel" aria-label="Navigation">
      <div className="flex items-center gap-2 border-b px-3 py-2">
        {orgs.length > 1 ? (
          <select
            aria-label="Org"
            value={org?.id ?? ""}
            onChange={(e) => {
              // Leave the old org's project first, or the URL would pick its org again.
              const id = e.target.value;
              void navigate({ to: "/" }).then(() => setOrg(id));
            }}
            className="min-w-0 flex-1 rounded-md border bg-background px-2 py-1"
          >
            {orgs.map((o) => (
              <option key={o.id} value={o.id}>
                {o.name}
                {o.personal ? " (personal)" : ""}
              </option>
            ))}
          </select>
        ) : (
          <span className="flex-1 truncate font-medium">{org?.name ?? "Anastro"}</span>
        )}
        <ThemeToggle />
      </div>
      <nav className="min-h-0 flex-1 space-y-5 overflow-y-auto px-3 py-3">
        <section>
          <h2 className="mb-1.5 text-xs font-medium tracking-wide text-muted uppercase">Projects</h2>
          <ul className="space-y-0.5">
            {projects.map((p) => (
              <li key={p.id}>
                <Link
                  to="/projects/$projectId"
                  params={{ projectId: p.id }}
                  className={cn(
                    "block truncate rounded px-1.5 py-0.5 hover:bg-background",
                    p.id === project?.id && "font-medium text-foreground",
                  )}
                >
                  {p.id === project?.id ? "▾" : "▸"} {p.name}
                </Link>
                {p.id === project?.id && <Threads project={p} />}
              </li>
            ))}
          </ul>
          {org && <NewProject org={org.id} />}
        </section>
        {project && <Machines project={project} />}
        <section>
          <h2 className="mb-1.5 text-xs font-medium tracking-wide text-muted uppercase">Ops</h2>
          <div className="flex gap-2 px-1.5 text-muted">
            <Link to="/fleet" className="hover:text-foreground" activeProps={{ className: "text-foreground" }}>
              Fleet
            </Link>
            ·
            <Link to="/settings" className="hover:text-foreground" activeProps={{ className: "text-foreground" }}>
              Settings
            </Link>
          </div>
        </section>
      </nav>
      <footer className="space-y-1.5 border-t px-3 py-2">
        <Me />
        <StatusBadge />
      </footer>
    </aside>
  );
}

function Threads({ project }: { project: Project }) {
  const threads = useQuery(threadsQuery(project.id));
  const { threadId } = useParams({ strict: false }) as { threadId?: string };
  const navigate = useNavigate();
  const list = threads.data ?? [];

  // j / k move between the project's threads (§15.1), unless you're typing.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const t = e.target as HTMLElement;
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
      <div className="py-1 pl-4">
        <Rows n={2} />
      </div>
    );
  if (threads.isError) return <p className="pl-4 text-xs text-muted">{threads.error.message}</p>;
  return (
    <ul className="mt-0.5 space-y-0.5 pl-3">
      {list.map((t) => (
        <li key={t.id}>
          <Link
            to="/projects/$projectId/threads/$threadId"
            params={{ projectId: project.id, threadId: t.id }}
            className={cn(
              "flex items-center gap-2 rounded px-1.5 py-0.5 text-muted hover:bg-background hover:text-foreground",
              t.id === threadId && "bg-background text-foreground",
            )}
          >
            <ThreadDot status={t.status} />
            <span className="truncate">{t.title || "Untitled"}</span>
          </Link>
        </li>
      ))}
      {list.length === 0 && <li className="px-1.5 text-xs text-muted">No threads yet</li>}
    </ul>
  );
}

function Machines({ project }: { project: Project }) {
  const machines = useQuery(machinesQuery({ project: project.id }));
  const list = (machines.data ?? []).filter((m) => m.state !== "destroyed");
  const inspect = useUi((s) => s.inspect);
  return (
    <section>
      <h2 className="mb-1.5 text-xs font-medium tracking-wide text-muted uppercase">
        <Link to="/machines" search={{ project: project.id }} className="hover:text-foreground">
          Machines ({list.length})
        </Link>
      </h2>
      <ul className="space-y-0.5">
        {list.map((m) => (
          <li key={m.id}>
            <button
              type="button"
              onClick={() => inspect("machine", m.id)}
              className="flex w-full items-center gap-2 rounded px-1.5 py-0.5 text-left text-muted hover:bg-background hover:text-foreground"
            >
              <Hexagon className="size-3" />
              <span className="flex-1 truncate">{m.name}</span>
              <MachineDot state={m.state} />
            </button>
          </li>
        ))}
        {list.length === 0 && <li className="px-1.5 text-xs text-muted">No machines</li>}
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
      <button
        type="button"
        onClick={() => setName("")}
        className="mt-1 flex items-center gap-1 px-1.5 text-xs text-muted hover:text-foreground"
      >
        <Plus className="size-3" /> New project
      </button>
    );
  return (
    <form
      className="mt-1 space-y-1"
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
        className="w-full rounded-md border bg-background px-2 py-1 font-mono text-xs outline-none focus:border-accent"
      />
      {create.isError && <p className="text-xs text-red-400">{errorMessage(create.error)}</p>}
    </form>
  );
}

function ThemeToggle() {
  const { theme, setTheme } = useUi();
  useEffect(() => {
    document.documentElement.classList.toggle("dark", theme === "dark");
  }, [theme]);
  return (
    <button
      type="button"
      aria-label={theme === "dark" ? "Light mode" : "Dark mode"}
      onClick={() => setTheme(theme === "dark" ? "light" : "dark")}
      className="text-muted hover:text-foreground"
    >
      {theme === "dark" ? <Sun className="size-4" /> : <Moon className="size-4" />}
    </button>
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
      <span className="flex-1 truncate">{me.name}</span>
      <button
        type="button"
        onClick={() => signOut.mutate()}
        className="flex items-center gap-1 text-muted hover:text-foreground"
      >
        <LogOut className="size-3" /> Sign out
      </button>
    </div>
  );
}
