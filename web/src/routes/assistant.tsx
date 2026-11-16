// The assistant (docs/assistant.md §10): its home thread's chat, and beside it
// what it told you and did (notices, runs), its memory, timers and settings.
import { queryOptions, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { BellIcon, BotIcon, PauseIcon, PlayIcon, PlusIcon, ThumbsDownIcon, ThumbsUpIcon, Trash2Icon, ZapIcon } from "lucide-react";
import { useEffect, useState } from "react";
import { ApiError, api, call, errorMessage } from "@/api/client";
import type { components } from "@/api/cluster";
import { projectsQuery, threadQuery } from "@/api/queries";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Rows } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";
import { Textarea } from "@/components/ui/textarea";
import { ago } from "@/lib/format";
import { useCurrent } from "@/lib/org";
import { cn } from "@/lib/utils";
import { ThreadView } from "./thread";

type Assistant = components["schemas"]["Assistant"];
type Notice = components["schemas"]["Notice"];
type Timer = components["schemas"]["Timer"];

/** Your assistant in the org; null while it's off. */
export const assistantQuery = (org: string) =>
  queryOptions({
    queryKey: ["assistant", org],
    queryFn: async (): Promise<Assistant | null> => {
      try {
        return await call(api.GET("/v1/assistant", { params: { query: { org } } }));
      } catch (e) {
        if (e instanceof ApiError && e.status === 404) return null;
        throw e;
      }
    },
    refetchInterval: 15_000,
  });

const noticesQuery = (org: string) =>
  queryOptions({
    queryKey: ["assistant", org, "notices"],
    queryFn: () => call(api.GET("/v1/assistant/notices", { params: { query: { org } } })),
    refetchInterval: 15_000,
  });

const runsQuery = (org: string) =>
  queryOptions({
    queryKey: ["assistant", org, "runs"],
    queryFn: () => call(api.GET("/v1/assistant/runs", { params: { query: { org } } })),
    refetchInterval: 15_000,
  });

const memoryQuery = (org: string) =>
  queryOptions({
    queryKey: ["assistant", org, "memory"],
    queryFn: () => call(api.GET("/v1/assistant/memory", { params: { query: { org } } })),
  });

const timersQuery = (org: string) =>
  queryOptions({
    queryKey: ["assistant", org, "timers"],
    queryFn: () => call(api.GET("/v1/assistant/timers", { params: { query: { org } } })),
  });

/** The number of notices you haven't read, for the sidebar's badge. */
export function useAssistantUnread(): number {
  const { org } = useCurrent();
  return useQuery({ ...assistantQuery(org?.id ?? ""), enabled: !!org }).data?.unread ?? 0;
}

export function AssistantPage() {
  const { org } = useCurrent();
  const a = useQuery({ ...assistantQuery(org?.id ?? ""), enabled: !!org });
  if (!org || a.isPending) return <Rows n={4} />;
  if (a.isError) return <p className="p-6 text-destructive-foreground">{errorMessage(a.error)}</p>;
  if (!a.data) return <TurnOn org={org.id} />;
  return <Home org={org.id} assistant={a.data} />;
}

function TurnOn({ org }: { org: string }) {
  const qc = useQueryClient();
  const [timezone, setTimezone] = useState(() => Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC");
  const [brief, setBrief] = useState("08:00");
  const [withBrief, setWithBrief] = useState(true);
  const on = useMutation({
    mutationFn: () =>
      call(
        api.POST("/v1/assistant", {
          params: { query: { org } },
          body: { timezone, ...(withBrief ? { morning_brief: brief } : {}) },
        }),
      ),
    onSuccess: (a) => qc.setQueryData(assistantQuery(org).queryKey, a),
  });
  return (
    <div className="mx-auto flex w-full max-w-lg flex-col gap-5 p-8">
      <div className="flex items-center gap-2 text-lg font-semibold">
        <BotIcon className="size-5" /> Your assistant
      </div>
      <p className="text-muted-foreground">
        An agent that keeps working while you're away. It watches your threads, wakes when one finishes, fails or waits on
        you, remembers what matters, and tells you only what's worth your attention. It acts with your access and no more, and
        in the background it only reads and tells you: it starts or steers threads only when you ask it to here.
      </p>
      <label className="flex flex-col gap-1.5">
        <span className="text-xs text-muted-foreground">Timezone</span>
        <Input value={timezone} onChange={(e) => setTimezone(e.target.value)} />
      </label>
      <label className="flex items-center gap-3">
        <Switch checked={withBrief} onCheckedChange={setWithBrief} />
        <span>Morning brief on weekdays at</span>
        <Input className="w-24" value={brief} disabled={!withBrief} onChange={(e) => setBrief(e.target.value)} />
      </label>
      {on.isError && <p className="text-destructive-foreground">{errorMessage(on.error)}</p>}
      <div>
        <Button onClick={() => on.mutate()} disabled={on.isPending}>
          Turn on
        </Button>
      </div>
    </div>
  );
}

const TABS = [
  ["activity", "Activity"],
  ["memory", "Memory"],
  ["timers", "Timers"],
  ["settings", "Settings"],
] as const;
type Tab = (typeof TABS)[number][0];

function Home({ org, assistant }: { org: string; assistant: Assistant }) {
  const [tab, setTab] = useState<Tab>("activity");
  const home = assistant.home_thread;
  const homeProject = assistant.projects[0];
  return (
    <div className="flex min-h-0 flex-1">
      <div className="flex min-h-0 min-w-0 flex-1 flex-col">
        {home && homeProject ? <ThreadView key={home} projectId={homeProject} threadId={home} /> : <p className="p-6">Its home thread is gone.</p>}
      </div>
      <aside className="flex w-[24rem] shrink-0 flex-col border-l max-lg:hidden" aria-label="Assistant">
        <div className="flex items-center gap-2 border-b px-3 py-2">
          <BotIcon className="size-4" />
          <span className="font-medium">Assistant</span>
          <StatusBadge assistant={assistant} />
          <WakeButton org={org} />
        </div>
        <div className="flex gap-1 border-b px-2 py-1.5" role="tablist">
          {TABS.map(([id, label]) => (
            <Button key={id} role="tab" aria-selected={tab === id} size="xs" variant={tab === id ? "secondary" : "ghost-muted"} onClick={() => setTab(id)}>
              {label}
              {id === "activity" && assistant.unread > 0 && <Badge size="sm">{assistant.unread}</Badge>}
            </Button>
          ))}
        </div>
        <div className="min-h-0 flex-1 overflow-y-auto p-3">
          {tab === "activity" && <Activity org={org} assistant={assistant} />}
          {tab === "memory" && <Memory org={org} />}
          {tab === "timers" && <Timers org={org} />}
          {tab === "settings" && <Settings org={org} assistant={assistant} />}
        </div>
      </aside>
    </div>
  );
}

function StatusBadge({ assistant }: { assistant: Assistant }) {
  const [label, variant] =
    assistant.status === "working" ? (["Working", "info"] as const) : assistant.status === "paused" ? (["Paused", "warning"] as const) : (["Asleep", "outline"] as const);
  return <Badge variant={variant}>{label}</Badge>;
}

function WakeButton({ org }: { org: string }) {
  const qc = useQueryClient();
  const wake = useMutation({
    mutationFn: () => call(api.POST("/v1/assistant/wake", { params: { query: { org } }, parseAs: "text" })),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ["assistant", org] }),
  });
  return (
    <Button className="ml-auto" size="xs" variant="outline" disabled={wake.isPending} onClick={() => wake.mutate()} title="Start a run now: a check-in on your threads">
      <ZapIcon /> Check in
    </Button>
  );
}

/** A link to a thread from its ID, once its project is known. */
function ThreadLink({ id, children }: { id: string; children: React.ReactNode }) {
  const t = useQuery(threadQuery(id));
  if (!t.data) return <span className="text-muted-foreground">{children}</span>;
  return (
    <Link to="/projects/$projectId/threads/$threadId" params={{ projectId: t.data.thread.project, threadId: id }} className="text-primary hover:underline">
      {children}
    </Link>
  );
}

function Activity({ org, assistant }: { org: string; assistant: Assistant }) {
  const qc = useQueryClient();
  const notices = useQuery(noticesQuery(org));
  const runs = useQuery(runsQuery(org));
  const readAll = useMutation({
    mutationFn: () => call(api.POST("/v1/assistant/notices/{id}/read", { params: { path: { id: "all" }, query: { org } }, parseAs: "text" })),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ["assistant", org] }),
  });
  // Seen here is read.
  const { mutate } = readAll;
  const unread = assistant.unread;
  useEffect(() => {
    if (unread === 0) return;
    const t = setTimeout(() => mutate(), 1500);
    return () => clearTimeout(t);
  }, [unread, mutate]);
  return (
    <div className="flex flex-col gap-5">
      <section className="flex flex-col gap-2">
        <h3 className="flex items-center gap-1.5 text-xs font-medium text-muted-foreground">
          <BellIcon className="size-3.5" /> Notices
        </h3>
        {notices.isPending ? (
          <Rows n={2} />
        ) : (notices.data ?? []).length === 0 ? (
          <p className="text-muted-foreground">Nothing yet. Most runs end quietly; it tells you only what needs you.</p>
        ) : (
          notices.data!.map((n) => <NoticeCard key={n.id} org={org} notice={n} />)
        )}
      </section>
      <section className="flex flex-col gap-2">
        <h3 className="text-xs font-medium text-muted-foreground">Runs</h3>
        {runs.isPending ? (
          <Rows n={2} />
        ) : (runs.data ?? []).length === 0 ? (
          <p className="text-muted-foreground">No runs yet. One starts when a thread of yours finishes, fails or waits on you, or a timer fires.</p>
        ) : (
          runs.data!.map((r) => (
            <div key={r.thread} className="rounded-lg border px-2.5 py-2">
              <div className="flex items-center gap-2">
                <Link
                  to="/projects/$projectId/threads/$threadId"
                  params={{ projectId: assistant.projects[0] ?? "", threadId: r.thread }}
                  className="min-w-0 flex-1 truncate font-medium hover:underline"
                >
                  {r.title}
                </Link>
                <span className="text-xs text-muted-foreground">{ago(r.created_at)}</span>
              </div>
              <div className="mt-1 text-xs text-muted-foreground">
                {r.status} · {r.notices === 0 ? "stayed quiet" : `${r.notices} notice${r.notices === 1 ? "" : "s"}`}
              </div>
              <ul className="mt-1 list-disc ps-4 text-xs text-muted-foreground">
                {r.woke_on.map((w) => (
                  <li key={w.id}>{w.summary}</li>
                ))}
              </ul>
            </div>
          ))
        )}
      </section>
    </div>
  );
}

function NoticeCard({ org, notice: n }: { org: string; notice: Notice }) {
  const qc = useQueryClient();
  const feedback = useMutation({
    mutationFn: (fb: "useful" | "not_useful") =>
      call(api.POST("/v1/assistant/notices/{id}/feedback", { params: { path: { id: n.id }, query: { org } }, body: { feedback: fb }, parseAs: "text" })),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ["assistant", org, "notices"] }),
  });
  return (
    <div className={cn("rounded-lg border px-2.5 py-2", !n.read_at && "border-primary/50 bg-primary/4")}>
      <div className="flex items-start gap-2">
        <span className="min-w-0 flex-1 font-medium">{n.title}</span>
        {n.urgency !== "normal" && <Badge variant={n.urgency === "high" ? "warning" : "outline"}>{n.urgency}</Badge>}
        {n.kind !== "message" && <Badge variant="info">{n.kind}</Badge>}
      </div>
      {n.body && <p className="mt-1 whitespace-pre-wrap text-muted-foreground">{n.body}</p>}
      {(n.links.length > 0 || n.run) && (
        <div className="mt-1.5 flex flex-wrap gap-x-3 gap-y-1 text-xs">
          {n.links
            .filter((l) => l.kind === "thread" || l.kind === "run")
            .map((l) => (
              <ThreadLink key={l.id} id={l.id}>
                {l.title || (l.kind === "run" ? "the run" : "thread")}
              </ThreadLink>
            ))}
          {n.run && <ThreadLink id={n.run}>why</ThreadLink>}
        </div>
      )}
      <div className="mt-1.5 flex items-center gap-1 text-xs text-muted-foreground">
        <span className="flex-1">{ago(n.created_at)}</span>
        <Button size="icon-xs" variant={n.feedback === "useful" ? "secondary" : "ghost-muted"} aria-label="Useful" onClick={() => feedback.mutate("useful")}>
          <ThumbsUpIcon />
        </Button>
        <Button size="icon-xs" variant={n.feedback === "not_useful" ? "secondary" : "ghost-muted"} aria-label="Not useful" onClick={() => feedback.mutate("not_useful")}>
          <ThumbsDownIcon />
        </Button>
      </div>
    </div>
  );
}

function Memory({ org }: { org: string }) {
  const qc = useQueryClient();
  const list = useQuery(memoryQuery(org));
  const [open, setOpen] = useState<string>();
  const [newPath, setNewPath] = useState("");
  const paths = new Set((list.data ?? []).map((f) => f.path));
  const shown = [...(paths.has("instructions.md") ? [] : ["instructions.md"]), ...(list.data ?? []).map((f) => f.path)];
  return (
    <div className="flex flex-col gap-2">
      <p className="text-xs text-muted-foreground">
        What it remembers. instructions.md is yours: how you want it to behave. It keeps the rest and you can change any of it.
      </p>
      {list.isPending ? (
        <Rows n={3} />
      ) : (
        shown.map((path) => (
          <div key={path} className="rounded-lg border">
            <button type="button" className="flex w-full items-center gap-2 px-2.5 py-1.5 text-left" onClick={() => setOpen(open === path ? undefined : path)}>
              <span className="font-mono text-xs">{path}</span>
              <span className="min-w-0 flex-1 truncate text-xs text-muted-foreground">{list.data?.find((f) => f.path === path)?.summary ?? "(empty)"}</span>
            </button>
            {open === path && <MemoryEditor org={org} path={path} onDone={() => void qc.invalidateQueries({ queryKey: memoryQuery(org).queryKey })} />}
          </div>
        ))
      )}
      <form
        className="flex gap-1.5"
        onSubmit={(e) => {
          e.preventDefault();
          if (newPath.trim()) setOpen(newPath.trim());
          setNewPath("");
        }}
      >
        <Input size="sm" placeholder="notes/topic.md" value={newPath} onChange={(e) => setNewPath(e.target.value)} />
        <Button size="sm" variant="outline" type="submit">
          <PlusIcon /> New
        </Button>
      </form>
      {open && !shown.includes(open) && <div className="rounded-lg border"><MemoryEditor org={org} path={open} onDone={() => void qc.invalidateQueries({ queryKey: memoryQuery(org).queryKey })} /></div>}
    </div>
  );
}

function MemoryEditor({ org, path, onDone }: { org: string; path: string; onDone(): void }) {
  const file = useQuery({
    queryKey: ["assistant", org, "memory", path],
    queryFn: async () => {
      try {
        return await call(api.GET("/v1/assistant/memory/file", { params: { query: { org, path } } }));
      } catch (e) {
        if (e instanceof ApiError && e.status === 404) return null;
        throw e;
      }
    },
  });
  const [text, setText] = useState<string>();
  const value = text ?? file.data?.content ?? "";
  const save = useMutation({
    mutationFn: () =>
      call(api.PUT("/v1/assistant/memory/file", { params: { query: { org, path } }, body: { content: value, expected_version: file.data?.version ?? 0 } })),
    onSuccess: () => {
      setText(undefined);
      void file.refetch();
      onDone();
    },
  });
  const remove = useMutation({
    mutationFn: () => call(api.DELETE("/v1/assistant/memory/file", { params: { query: { org, path } }, parseAs: "text" })),
    onSuccess: () => {
      void file.refetch();
      onDone();
    },
  });
  if (file.isPending) return <Rows n={2} />;
  return (
    <div className="flex flex-col gap-1.5 border-t p-2">
      <Textarea className="min-h-40 font-mono text-xs" value={value} onChange={(e) => setText(e.target.value)} />
      {(save.isError || remove.isError) && <p className="text-xs text-destructive-foreground">{errorMessage(save.error ?? remove.error)}</p>}
      <div className="flex items-center gap-1.5 text-xs text-muted-foreground">
        <span className="flex-1">{file.data ? `v${file.data.version}, by ${file.data.updated_by}, ${ago(file.data.updated_at)}` : "new"}</span>
        {file.data && (
          <Button size="xs" variant="ghost-muted" onClick={() => remove.mutate()} disabled={remove.isPending}>
            <Trash2Icon /> Delete
          </Button>
        )}
        <Button size="xs" onClick={() => save.mutate()} disabled={save.isPending || text === undefined}>
          Save
        </Button>
      </div>
    </div>
  );
}

function Timers({ org }: { org: string }) {
  const qc = useQueryClient();
  const list = useQuery(timersQuery(org));
  const [note, setNote] = useState("");
  const [when, setWhen] = useState("every 4h");
  const refresh = () => void qc.invalidateQueries({ queryKey: timersQuery(org).queryKey });
  const add = useMutation({
    mutationFn: () => {
      const minutes = /^in (\d+)\s*m(in(utes?)?)?$/.exec(when.trim());
      const body = minutes ? { note, in_secs: Number(minutes[1]) * 60 } : { note, every: when.trim() };
      return call(api.POST("/v1/assistant/timers", { params: { query: { org } }, body }));
    },
    onSuccess: () => {
      setNote("");
      refresh();
    },
  });
  const toggle = useMutation({
    mutationFn: (t: Timer) => call(api.PATCH("/v1/assistant/timers/{id}", { params: { path: { id: t.id }, query: { org } }, body: { enabled: !t.enabled } })),
    onSuccess: refresh,
  });
  const cancel = useMutation({
    mutationFn: (t: Timer) => call(api.DELETE("/v1/assistant/timers/{id}", { params: { path: { id: t.id }, query: { org } }, parseAs: "text" })),
    onSuccess: refresh,
  });
  return (
    <div className="flex flex-col gap-2">
      {list.isPending ? (
        <Rows n={2} />
      ) : (list.data ?? []).length === 0 ? (
        <p className="text-muted-foreground">No timers. Ask it to follow something up, or add one here.</p>
      ) : (
        list.data!.map((t) => (
          <div key={t.id} className="rounded-lg border px-2.5 py-2">
            <div className="flex items-center gap-2">
              <span className="min-w-0 flex-1 truncate font-medium">{t.name ?? (t.kind === "follow_up" ? "Follow-up" : "Schedule")}</span>
              {t.kind === "schedule" && <Switch checked={t.enabled} onCheckedChange={() => toggle.mutate(t)} aria-label="On" />}
              <Button size="icon-xs" variant="ghost-muted" aria-label="Cancel" onClick={() => cancel.mutate(t)}>
                <Trash2Icon />
              </Button>
            </div>
            <div className="mt-0.5 text-xs text-muted-foreground">
              {t.every ?? "once"} · next {t.enabled ? ago(t.next_fire_at) : "off"} · set by {t.created_by === "user" ? "you" : "it"}
            </div>
            <p className="mt-1 text-xs">{t.note}</p>
          </div>
        ))
      )}
      <form
        className="flex flex-col gap-1.5 rounded-lg border border-dashed p-2"
        onSubmit={(e) => {
          e.preventDefault();
          add.mutate();
        }}
      >
        <Input size="sm" placeholder="every 4h, daily 08:00, weekdays 17:30, in 30m" value={when} onChange={(e) => setWhen(e.target.value)} />
        <Textarea className="min-h-16 text-xs" placeholder="What to do when it fires" value={note} onChange={(e) => setNote(e.target.value)} />
        {add.isError && <p className="text-xs text-destructive-foreground">{errorMessage(add.error)}</p>}
        <Button size="xs" type="submit" disabled={!note.trim() || add.isPending}>
          <PlusIcon /> Add timer
        </Button>
      </form>
    </div>
  );
}

function Settings({ org, assistant }: { org: string; assistant: Assistant }) {
  const qc = useQueryClient();
  const projects = (useQuery(projectsQuery).data ?? []).filter((p) => p.org_id === org && !p.one_off_for);
  const [timezone, setTimezone] = useState(assistant.timezone);
  const [runModel, setRunModel] = useState(assistant.run_model ?? "");
  const [nudge, setNudge] = useState(String(Math.round(assistant.nudge_after_secs / 60)));
  const update = useMutation({
    mutationFn: (body: components["schemas"]["UpdateAssistant"]) => call(api.PATCH("/v1/assistant", { params: { query: { org } }, body })),
    onSuccess: (a) => qc.setQueryData(assistantQuery(org).queryKey, a),
  });
  const off = useMutation({
    mutationFn: () => call(api.DELETE("/v1/assistant", { params: { query: { org } }, parseAs: "text" })),
    onSuccess: () => qc.setQueryData(assistantQuery(org).queryKey, null),
  });
  const [confirming, setConfirming] = useState(false);
  const paused = assistant.status === "paused";
  const toggleProject = (id: string, on: boolean) => {
    const rest = assistant.projects.slice(1).filter((p) => p !== id);
    update.mutate({ projects: on ? [...rest, id] : rest });
  };
  return (
    <div className="flex flex-col gap-5">
      <section className="flex flex-col gap-2">
        <h3 className="text-xs font-medium text-muted-foreground">Projects it watches</h3>
        <p className="text-xs text-muted-foreground">Your one-off threads always. It reads only the projects you add, and starts threads only in them.</p>
        {projects.map((p) => (
          <label key={p.id} className="flex items-center gap-2">
            <Switch checked={assistant.projects.includes(p.id)} onCheckedChange={(on) => toggleProject(p.id, on)} />
            {p.display_name}
          </label>
        ))}
      </section>
      <section className="flex flex-col gap-2">
        <h3 className="text-xs font-medium text-muted-foreground">Timing</h3>
        <label className="flex flex-col gap-1">
          <span className="text-xs">Timezone</span>
          <Input size="sm" value={timezone} onChange={(e) => setTimezone(e.target.value)} onBlur={() => timezone !== assistant.timezone && update.mutate({ timezone })} />
        </label>
        <label className="flex flex-col gap-1">
          <span className="text-xs">Tell me a thread waits on me after (minutes)</span>
          <Input
            size="sm"
            inputMode="numeric"
            value={nudge}
            onChange={(e) => setNudge(e.target.value)}
            onBlur={() => Number(nudge) * 60 !== assistant.nudge_after_secs && update.mutate({ nudge_after_secs: Math.max(0, Number(nudge) || 0) * 60 })}
          />
        </label>
      </section>
      <section className="flex flex-col gap-2">
        <h3 className="text-xs font-medium text-muted-foreground">Models</h3>
        <p className="text-xs text-muted-foreground">The chat uses the model picked in its composer. Background runs can use a cheaper one.</p>
        <label className="flex flex-col gap-1">
          <span className="text-xs">Background runs</span>
          <Input
            size="sm"
            placeholder="Same as the chat"
            value={runModel}
            onChange={(e) => setRunModel(e.target.value)}
            onBlur={() => runModel !== (assistant.run_model ?? "") && update.mutate({ run_model: runModel })}
          />
        </label>
      </section>
      {update.isError && <p className="text-xs text-destructive-foreground">{errorMessage(update.error)}</p>}
      <section className="flex flex-wrap gap-2">
        <Button
          size="sm"
          variant="outline"
          onClick={() => update.mutate(paused ? { resume: true } : { paused_until: new Date(Date.now() + 365 * 86_400_000).toISOString() })}
        >
          {paused ? <PlayIcon /> : <PauseIcon />} {paused ? "Resume background runs" : "Pause background runs"}
        </Button>
        <Button size="sm" variant="destructive-outline" disabled={off.isPending} onClick={() => (confirming ? off.mutate() : setConfirming(true))}>
          {confirming ? "Delete its memory, timers and notices?" : "Turn off and forget"}
        </Button>
      </section>
    </div>
  );
}
