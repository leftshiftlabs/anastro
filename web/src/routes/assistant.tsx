// The assistant (docs/assistant.md §10): its chat, and beside it what needs you
// (approvals and questions first), what it told you, its runs, its memory and
// its timers. Its settings live under Settings → Assistant.
import { queryOptions, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import {
  BellIcon,
  BotIcon,
  CheckIcon,
  CircleAlertIcon,
  HistoryIcon,
  MailIcon,
  PencilIcon,
  PlusIcon,
  SettingsIcon,
  ThumbsDownIcon,
  ThumbsUpIcon,
  Trash2Icon,
  ZapIcon,
} from "lucide-react";
import { createContext, type KeyboardEvent, type ReactNode, useCallback, useContext, useEffect, useId, useRef, useState } from "react";
import { ApiError, api, call, errorMessage } from "@/api/client";
import type { components } from "@/api/cluster";
import { threadQuery } from "@/api/queries";
import { Markdown } from "@/components/chat/markdown";
import { Confirm } from "@/components/confirm";
import { NavToggle } from "@/components/nav-toggle";
import { notify } from "@/components/notices";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Rows } from "@/components/ui/skeleton";
import { Spinner } from "@/components/ui/spinner";
import { Switch } from "@/components/ui/switch";
import { Textarea } from "@/components/ui/textarea";
import { ago } from "@/lib/format";
import { useCurrent } from "@/lib/org";
import { useUi } from "@/lib/store";
import { cn } from "@/lib/utils";
import { ThreadView } from "./thread";

type Assistant = components["schemas"]["Assistant"];
type Notice = components["schemas"]["Notice"];
type Timer = components["schemas"]["Timer"];
type Run = components["schemas"]["Run"];
type MemoryEntry = components["schemas"]["MemoryEntry"];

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
    queryFn: () => call(api.GET("/v1/assistant/notices", { params: { query: { org, limit: 100 } } })),
    refetchInterval: 15_000,
  });

export const runsQuery = (org: string) =>
  queryOptions({
    queryKey: ["assistant", org, "runs"],
    queryFn: () => call(api.GET("/v1/assistant/runs", { params: { query: { org } } })),
    refetchInterval: 15_000,
  });

const memoryQuery = (org: string) =>
  queryOptions({
    queryKey: ["assistant", org, "memory"],
    queryFn: () => call(api.GET("/v1/assistant/memory", { params: { query: { org } } })),
    refetchInterval: 30_000,
  });

const grantsQuery = (org: string) =>
  queryOptions({
    queryKey: ["assistant", org, "grants"],
    queryFn: () => call(api.GET("/v1/assistant/grants", { params: { query: { org } } })),
    refetchInterval: 30_000,
  });

const watchesQuery = (org: string) =>
  queryOptions({
    queryKey: ["assistant", org, "watches"],
    queryFn: () => call(api.GET("/v1/assistant/watches", { params: { query: { org } } })),
    refetchInterval: 30_000,
  });

const proposalsQuery = (org: string) =>
  queryOptions({
    queryKey: ["assistant", org, "proposals"],
    queryFn: () => call(api.GET("/v1/assistant/proposals", { params: { query: { org } } })),
  });

const timersQuery = (org: string) =>
  queryOptions({
    queryKey: ["assistant", org, "timers"],
    queryFn: () => call(api.GET("/v1/assistant/timers", { params: { query: { org } } })),
    refetchInterval: 30_000,
  });

/** The sidebar's badge: notices you haven't read, and whether any needs you. */
export function useAssistantBadge(): { unread: number; urgent: number } {
  const { org } = useCurrent();
  const a = useQuery({ ...assistantQuery(org?.id ?? ""), enabled: !!org }).data;
  return { unread: a?.unread ?? 0, urgent: a?.urgent ?? 0 };
}

// Words

/** `morning-brief` as people read it. */
export function timerLabel(t: Pick<Timer, "name" | "kind">): string {
  if (!t.name) return t.kind === "follow_up" ? "Follow-up" : "Schedule";
  const builtIn: Record<string, string> = { checkin: "Connector check-in", dream: "Weekly tidy-up", "morning-brief": "Morning brief" };
  if (builtIn[t.name]) return builtIn[t.name];
  const words = t.name.replace(/-/g, " ");
  return words.charAt(0).toUpperCase() + words.slice(1);
}

/** A schedule as a sentence: `weekdays 08:00` is "Weekdays at 08:00". */
export function scheduleLabel(every: string | null | undefined): string {
  if (!every) return "Once";
  const m = /^every (\d+)\s*(m|h)$/.exec(every.trim());
  if (m) {
    const n = Number(m[1]);
    const unit = m[2] === "h" ? "hour" : "minute";
    return n === 1 ? `Every ${unit}` : `Every ${n} ${unit}s`;
  }
  const d = /^(daily|weekdays) (\d\d:\d\d)$/.exec(every.trim());
  if (d) return `${d[1] === "daily" ? "Every day" : "Weekdays"} at ${d[2]}`;
  const w = /^weekly (mon|tue|wed|thu|fri|sat|sun) (\d\d:\d\d)$/.exec(every.trim());
  const days: Record<string, string> = { mon: "Mondays", tue: "Tuesdays", wed: "Wednesdays", thu: "Thursdays", fri: "Fridays", sat: "Saturdays", sun: "Sundays" };
  if (w) return `${days[w[1]]} at ${w[2]}`;
  return every;
}

/** A time in the assistant's timezone: "Tue 08:00", today's without the day. */
export function when(at: string, timezone: string, now = new Date()): string {
  const t = new Date(at);
  const day = (d: Date) => d.toLocaleDateString("en-CA", { timeZone: timezone });
  const time = t.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit", timeZone: timezone });
  if (day(t) === day(now)) return time;
  const tomorrow = new Date(now.getTime() + 86_400_000);
  if (day(t) === day(tomorrow)) return `tomorrow ${time}`;
  return `${t.toLocaleDateString(undefined, { weekday: "short", timeZone: timezone })} ${time}`;
}

const STATUS_LABEL: Record<string, string> = {
  starting: "Starting",
  running: "Working",
  waiting: "Waiting on you",
  idle: "Done",
  failed: "Failed",
  archived: "Archived",
};

/** What the server said, as something to do about it. */
function friendly(e: unknown): string {
  const m = errorMessage(e);
  if (/^every:/.test(m)) return "Pick how often it repeats: every few minutes or hours, daily or on weekdays at a time.";
  if (/at most every (\d+) minutes/.test(m)) return m.replace(/^a schedule fires/, "A timer can repeat");
  if (/at least a minute away/.test(m)) return "Pick a time at least a minute from now.";
  if (/timers already/.test(m)) return "That's the most timers it keeps: delete one first.";
  if (/memory paths/.test(m)) return "Names use lowercase letters, digits and dashes.";
  if (/too large|bytes/.test(m)) return "That's longer than a memory file may be: shorten it.";
  if (/timezone/i.test(m)) return "That isn't a timezone: pick one from the list, such as Europe/Berlin.";
  return m.charAt(0).toUpperCase() + m.slice(1);
}

// The page

export function AssistantPage() {
  const { org } = useCurrent();
  const a = useQuery({ ...assistantQuery(org?.id ?? ""), enabled: !!org });
  if (!org || a.isPending) return <Rows n={4} />;
  if (a.isError) return <p className="p-6 text-destructive-foreground">{errorMessage(a.error)}</p>;
  if (!a.data) return <TurnOn org={org.id} />;
  return <Home org={org.id} assistant={a.data} />;
}

const TIMEZONES: string[] = (() => {
  try {
    return (Intl as unknown as { supportedValuesOf(k: string): string[] }).supportedValuesOf("timeZone");
  } catch {
    return [];
  }
})();
const validTimezone = (tz: string) => tz === "UTC" || TIMEZONES.length === 0 || TIMEZONES.includes(tz);

/** A timezone field: any IANA name, suggested as you type. */
export function TimezoneInput({ id, value, onChange, onBlur }: { id?: string; value: string; onChange(v: string): void; onBlur?(): void }) {
  const list = useId();
  return (
    <>
      <Input id={id} list={list} value={value} onChange={(e) => onChange(e.target.value)} onBlur={onBlur} aria-invalid={!validTimezone(value) || undefined} />
      <datalist id={list}>
        {TIMEZONES.map((tz) => (
          <option key={tz} value={tz} />
        ))}
      </datalist>
    </>
  );
}

function TurnOn({ org }: { org: string }) {
  const qc = useQueryClient();
  const [timezone, setTimezone] = useState(() => Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC");
  const [brief, setBrief] = useState("08:00");
  const [withBrief, setWithBrief] = useState(true);
  const tz = useId();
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
    <div className="mx-auto flex w-full max-w-lg flex-col gap-5 overflow-y-auto p-8">
      <div className="flex items-center gap-2 text-lg font-semibold">
        <BotIcon className="size-5" /> Your assistant
      </div>
      <div className="space-y-2 text-muted-foreground">
        <p>An agent that keeps an eye on your threads while you're away, and tells you only what's worth your attention.</p>
        <ul className="list-disc space-y-1 ps-5">
          <li>It wakes when a thread of yours finishes, fails or waits on you, and on timers you or it set.</li>
          <li>In the background it only reads. It starts or messages threads only when you ask it to in its chat.</li>
          <li>It remembers what you tell it, and you can read and change all of it.</li>
          <li>It uses your model account, so its runs count toward your usage.</li>
        </ul>
      </div>
      <div className="flex flex-col gap-1.5">
        <label htmlFor={tz} className="text-xs text-muted-foreground">
          Timezone, for its timers
        </label>
        <TimezoneInput id={tz} value={timezone} onChange={setTimezone} />
      </div>
      <label className="flex items-center gap-3">
        <Switch checked={withBrief} onCheckedChange={setWithBrief} />
        <span>Morning brief on weekdays at</span>
        <Input type="time" className="w-28" value={brief} disabled={!withBrief} onChange={(e) => setBrief(e.target.value)} aria-label="Morning brief time" />
      </label>
      {on.isError && <p className="text-destructive-foreground">{friendly(on.error)}</p>}
      <div>
        <Button onClick={() => on.mutate()} disabled={on.isPending || !validTimezone(timezone)}>
          {on.isPending && <Spinner />} Turn on
        </Button>
      </div>
    </div>
  );
}

const TABS = [
  ["activity", "Activity"],
  ["memory", "Memory"],
  ["timers", "Timers"],
] as const;
type Tab = (typeof TABS)[number][0];
type View = "chat" | Tab;

/** Tabs that are tabs: one stop in the tab order, arrow keys between them. */
function TabList<T extends string>({
  label,
  tabs,
  value,
  onChange,
  idBase,
  badge,
  className,
}: {
  label: string;
  tabs: readonly (readonly [T, string])[];
  value: T;
  onChange(v: T): void;
  idBase: string;
  badge?: (id: T) => ReactNode;
  className?: string;
}) {
  const refs = useRef<(HTMLButtonElement | null)[]>([]);
  const onKey = (e: KeyboardEvent, i: number) => {
    const step = e.key === "ArrowRight" ? 1 : e.key === "ArrowLeft" ? -1 : 0;
    const to = e.key === "Home" ? 0 : e.key === "End" ? tabs.length - 1 : step ? (i + step + tabs.length) % tabs.length : -1;
    if (to < 0) return;
    e.preventDefault();
    onChange(tabs[to][0]);
    refs.current[to]?.focus();
  };
  return (
    <div role="tablist" aria-label={label} className={cn("flex gap-1", className)}>
      {tabs.map(([id, text], i) => (
        <Button
          key={id}
          ref={(el) => {
            refs.current[i] = el;
          }}
          role="tab"
          id={`${idBase}-tab-${id}`}
          aria-selected={value === id}
          aria-controls={`${idBase}-panel-${id}`}
          tabIndex={value === id ? 0 : -1}
          size="xs"
          variant={value === id ? "secondary" : "ghost-muted"}
          onClick={() => onChange(id)}
          onKeyDown={(e) => onKey(e, i)}
        >
          {text}
          {badge?.(id)}
        </Button>
      ))}
    </div>
  );
}

/** Open one of its memory files in the Memory tab: what a notice says it relied on (§5.5). */
const OpenMemory = createContext<((path: string) => void) | undefined>(undefined);

function Home({ org, assistant }: { org: string; assistant: Assistant }) {
  const qc = useQueryClient();
  const [tab, setTab] = useState<Tab>("activity");
  const [memoryFile, setMemoryFile] = useState<{ path: string }>();
  // On a narrow screen one thing at a time: the chat, or one of the panel's tabs.
  const [view, setView] = useState<View>("chat");
  const idBase = useId();
  const home = assistant.home_thread;
  const homeProject = assistant.projects[0];
  const restart = useMutation({
    mutationFn: () => call(api.POST("/v1/assistant", { params: { query: { org } }, body: {} })),
    onSuccess: (a) => qc.setQueryData(assistantQuery(org).queryKey, a),
    onError: (e) => notify(`Starting a new chat: ${errorMessage(e)}`),
  });
  const badge = (id: View) =>
    id === "activity" && assistant.unread > 0 ? (
      <Badge size="sm" variant={assistant.urgent > 0 ? "destructive" : "default"}>
        {assistant.unread}
      </Badge>
    ) : null;
  const pick = (v: View) => {
    setView(v);
    if (v !== "chat") setTab(v);
  };
  const openMemory = useCallback((path: string) => {
    setMemoryFile({ path });
    setView("memory");
    setTab("memory");
  }, []);
  const chat = {
    intro: <Welcome threadId={home ?? ""} />,
    after: <ChatNotices org={org} onOpen={() => pick("activity")} />,
    header: <StatusBadge assistant={assistant} className="lg:hidden" />,
  };
  return (
    <OpenMemory.Provider value={openMemory}>
      <div className="flex min-h-0 flex-1 flex-col">
        <TabList
          label="Assistant"
          idBase={`${idBase}-narrow`}
          tabs={[["chat", "Chat"], ...TABS] as const}
          value={view}
          onChange={pick}
          badge={badge}
          className="border-b px-2 py-1.5 lg:hidden"
        />
        <div className="flex min-h-0 flex-1">
          <div className={cn("flex min-h-0 min-w-0 flex-1 flex-col", view !== "chat" && "max-lg:hidden")}>
            {home && homeProject ? (
              <ThreadView key={home} projectId={homeProject} threadId={home} assistant={chat} />
            ) : (
              <div className="m-auto max-w-sm space-y-3 p-6 text-center">
                <p className="text-muted-foreground">Its chat is gone: the project that held it was deleted. Its memory and timers are still here.</p>
                <Button onClick={() => restart.mutate()} disabled={restart.isPending}>
                  Start a new chat
                </Button>
              </div>
            )}
          </div>
          <aside className={cn("flex w-[24rem] shrink-0 flex-col border-l max-lg:w-full max-lg:border-l-0", view === "chat" && "max-lg:hidden")} aria-label="Assistant">
            <div className="flex items-center gap-2 border-b px-3 py-2 max-lg:hidden">
              <BotIcon className="size-4" />
              <span className="font-medium">Assistant</span>
              <StatusBadge assistant={assistant} />
              <div className="ml-auto flex items-center gap-1">
                <WakeButton org={org} assistant={assistant} />
                <SettingsLink />
              </div>
            </div>
            <div className="flex items-center gap-2 border-b px-3 py-2 lg:hidden">
              <NavToggle />
              <StatusBadge assistant={assistant} />
              <div className="ml-auto flex items-center gap-1">
                <WakeButton org={org} assistant={assistant} />
                <SettingsLink />
              </div>
            </div>
            <TabList label="Assistant panel" idBase={idBase} tabs={TABS} value={tab} onChange={pick} badge={badge} className="border-b px-2 py-1.5 max-lg:hidden" />
            <div role="tabpanel" id={`${idBase}-panel-${tab}`} aria-labelledby={`${idBase}-tab-${tab}`} className="min-h-0 flex-1 overflow-y-auto p-3">
              {tab === "activity" && <Activity org={org} />}
              {tab === "memory" && <Memory org={org} focus={memoryFile} />}
              {tab === "timers" && <Timers org={org} assistant={assistant} />}
            </div>
          </aside>
        </div>
      </div>
    </OpenMemory.Provider>
  );
}

/** The memory a notice says it relied on, each opening in the Memory tab. */
function ReliedOn({ paths }: { paths: string[] }) {
  const open = useContext(OpenMemory);
  return (
    <p className="mt-1.5 flex flex-wrap items-baseline gap-x-2 text-xs text-muted-foreground">
      <span>From its memory:</span>
      {paths.map((p) =>
        open ? (
          <button key={p} type="button" className="font-mono text-foreground underline-offset-4 hover:underline" onClick={() => open(p)}>
            {p}
          </button>
        ) : (
          <span key={p} className="font-mono">
            {p}
          </span>
        ),
      )}
    </p>
  );
}

function SettingsLink() {
  return (
    <Button size="icon-xs" variant="ghost-muted" aria-label="Assistant settings" title="Assistant settings" render={<Link to="/settings/assistant" />}>
      <SettingsIcon />
    </Button>
  );
}

/** Asleep, working or paused, and when it next wakes. */
function StatusBadge({ assistant: a, className }: { assistant: Assistant; className?: string }) {
  if (a.status === "working")
    return (
      <Badge variant="info" className={className}>
        <Spinner className="size-3" /> Working
      </Badge>
    );
  if (a.status === "over_budget")
    return (
      <Badge variant="warning" className={className} title="Background runs wait for tomorrow; its chat still works">
        Over today's budget
      </Badge>
    );
  if (a.status === "model_unavailable")
    return (
      <Badge variant="error" className={className} title="Pick another model in its settings">
        Model unavailable
      </Badge>
    );
  if (a.status === "paused") {
    const forever = !a.paused_until || new Date(a.paused_until).getTime() - Date.now() > 180 * 86_400_000;
    return (
      <Badge variant="warning" className={className}>
        {forever ? "Paused" : `Paused until ${when(a.paused_until!, a.timezone)}`}
      </Badge>
    );
  }
  return (
    <span className={cn("flex min-w-0 items-center gap-1.5 text-xs text-muted-foreground", className)}>
      <Badge variant="outline">Asleep</Badge>
      {a.next_timer_at && <span className="truncate" title="When its next timer fires">wakes {when(a.next_timer_at, a.timezone)}</span>}
    </span>
  );
}

function WakeButton({ org, assistant }: { org: string; assistant: Assistant }) {
  const qc = useQueryClient();
  const key = assistantQuery(org).queryKey;
  const wake = useMutation({
    mutationFn: () => call(api.POST("/v1/assistant/wake", { params: { query: { org } }, parseAs: "text" })),
    onSuccess: () => {
      notify("Checking in. It'll tell you if anything needs you.");
      // It starts within a couple of seconds; show it working meanwhile, then ask again.
      qc.setQueryData(key, (a: Assistant | null | undefined) => (a ? { ...a, status: "working" as const } : a));
      for (const ms of [3000, 8000, 20000]) setTimeout(() => void qc.invalidateQueries({ queryKey: ["assistant", org] }), ms);
    },
    onError: (e) => notify(`Checking in: ${errorMessage(e)}`),
  });
  const busy = assistant.status === "working" || wake.isPending;
  return (
    <Button
      size="xs"
      variant="outline"
      disabled={busy || assistant.status === "paused"}
      onClick={() => wake.mutate()}
      title={assistant.status === "paused" ? "Resume it in its settings to check in" : "Look over your threads now and tell you what needs you"}
    >
      {busy ? <Spinner /> : <ZapIcon />} Check in
    </Button>
  );
}

// The chat

const SUGGESTIONS = [
  "What's waiting on me right now?",
  "Remind me tomorrow at 9 to check the deploy.",
  "Summarize what my threads did today.",
  "From now on, don't tell me about dependabot PRs.",
];

/** Its chat before you've said anything: what it does, and what to ask. */
function Welcome({ threadId }: { threadId: string }) {
  const setDraft = useUi((s) => s.setDraft);
  return (
    <div className="mx-auto mb-6 max-w-xl space-y-4 rounded-2xl border bg-muted/30 p-5">
      <div className="flex items-center gap-2 font-medium">
        <BotIcon className="size-4" /> Hi, I'm your assistant.
      </div>
      <p className="text-sm text-muted-foreground">
        I watch your threads and tell you when something needs you. Here you can ask me about them, have me start or nudge a thread, set
        reminders, or tell me how you like things done; I'll remember.
      </p>
      <div className="flex flex-wrap gap-2">
        {SUGGESTIONS.map((s) => (
          <Button key={s} size="xs" variant="outline" onClick={() => setDraft(threadId, s)}>
            {s}
          </Button>
        ))}
      </div>
    </div>
  );
}

/** Notices you haven't seen, at the end of its chat, where you'd look for them. */
function ChatNotices({ org, onOpen }: { org: string; onOpen(): void }) {
  const notices = useQuery(noticesQuery(org));
  const fresh = (notices.data ?? []).filter((n) => !n.read_at).slice(0, 3);
  if (fresh.length === 0) return null;
  const more = (notices.data ?? []).filter((n) => !n.read_at).length - fresh.length;
  return (
    <div className="space-y-2">
      <div className="flex items-center gap-1.5 text-xs font-medium text-muted-foreground">
        <BellIcon className="size-3.5" /> New from your assistant
      </div>
      {fresh.map((n) => (
        <NoticeCard key={n.id} org={org} notice={n} compact />
      ))}
      <Button size="xs" variant="ghost-muted" onClick={onOpen}>
        {more > 0 ? `${more} more in Activity` : "Open Activity"}
      </Button>
    </div>
  );
}

// Activity

/** Read once it has been on screen for a moment, not merely loaded. */
function useSeen(org: string, notice: Notice) {
  const qc = useQueryClient();
  const ref = useRef<HTMLDivElement>(null);
  const unread = !notice.read_at;
  useEffect(() => {
    const el = ref.current;
    if (!unread || !el || typeof IntersectionObserver === "undefined") return;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const observer = new IntersectionObserver(
      ([e]) => {
        clearTimeout(timer);
        if (!e.isIntersecting || document.visibilityState !== "visible") return;
        timer = setTimeout(() => {
          void call(
            api.POST("/v1/assistant/notices/{id}/read", { params: { path: { id: notice.id }, query: { org } }, parseAs: "text" }),
          ).then(() => qc.invalidateQueries({ queryKey: ["assistant", org] }));
        }, 1500);
      },
      { threshold: 0.6 },
    );
    observer.observe(el);
    return () => {
      clearTimeout(timer);
      observer.disconnect();
    };
  }, [org, notice.id, unread, qc]);
  return ref;
}

/** Notices new when you opened the page stay marked new until you leave it. */
const newThisVisit = new Set<string>();

function Activity({ org }: { org: string }) {
  const qc = useQueryClient();
  const notices = useQuery(noticesQuery(org));
  const all = notices.data ?? [];
  for (const n of all) if (!n.read_at) newThisVisit.add(n.id);
  useEffect(() => () => newThisVisit.clear(), []);
  const [earlier, setEarlier] = useState(5);
  const readAll = useMutation({
    mutationFn: () => call(api.POST("/v1/assistant/notices/{id}/read", { params: { path: { id: "all" }, query: { org } }, parseAs: "text" })),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ["assistant", org] }),
  });
  // Approvals, questions and urgent notices until they're dealt with; then they're the record, with the rest.
  const needsYou = all.filter((n) => (n.kind !== "message" || n.urgency === "high") && !n.read_at);
  const rest = all.filter((n) => !needsYou.includes(n));
  const fresh = rest.filter((n) => !n.read_at || newThisVisit.has(n.id));
  const old = rest.filter((n) => !fresh.includes(n));
  if (notices.isPending) return <Rows n={3} />;
  return (
    <div className="flex flex-col gap-5">
      {all.length === 0 && (
        <p className="text-muted-foreground">Nothing yet. Most runs end quietly: it tells you only what needs you.</p>
      )}
      {needsYou.length > 0 && (
        <Section title="Needs you" icon={<CircleAlertIcon className="size-3.5 text-destructive-foreground" />}>
          {needsYou.map((n) => (
            <NoticeCard key={n.id} org={org} notice={n} />
          ))}
        </Section>
      )}
      {fresh.length > 0 && (
        <Section
          title="New"
          icon={<BellIcon className="size-3.5" />}
          action={
            fresh.some((n) => !n.read_at) && (
              <Button size="xs" variant="ghost-muted" onClick={() => readAll.mutate()}>
                Mark all read
              </Button>
            )
          }
        >
          {fresh.map((n) => (
            <NoticeCard key={n.id} org={org} notice={n} />
          ))}
        </Section>
      )}
      {old.length > 0 && (
        <Section title="Earlier">
          {old.slice(0, earlier).map((n) => (
            <NoticeCard key={n.id} org={org} notice={n} />
          ))}
          {old.length > earlier && (
            <Button size="xs" variant="ghost-muted" onClick={() => setEarlier((e) => e + 10)}>
              Show {Math.min(10, old.length - earlier)} more
            </Button>
          )}
        </Section>
      )}
      <Runs org={org} />
    </div>
  );
}

function Section({ title, icon, action, children }: { title: string; icon?: ReactNode; action?: ReactNode; children: ReactNode }) {
  return (
    <section className="flex flex-col gap-2" aria-label={title}>
      <h3 className="flex min-h-6 items-center gap-1.5 text-xs font-medium text-muted-foreground">
        {icon}
        <span className="flex-1">{title}</span>
        {action}
      </h3>
      {children}
    </section>
  );
}

/** A link to a thread from its ID, once its project is known. */
function ThreadLink({ id, children, className }: { id: string; children: ReactNode; className?: string }) {
  const t = useQuery(threadQuery(id));
  if (!t.data) return <span className={cn("text-muted-foreground", className)}>{children}</span>;
  return (
    <Link
      to="/projects/$projectId/threads/$threadId"
      params={{ projectId: t.data.thread.project, threadId: id }}
      className={cn("text-primary hover:underline", className)}
    >
      {children}
    </Link>
  );
}

/** An approval or question a notice is about, decided where you read it. */
function Pending({ threadId, onResolved }: { threadId: string; onResolved(): void }) {
  const qc = useQueryClient();
  const t = useQuery({ ...threadQuery(threadId), refetchInterval: 15_000 });
  const resolved =
    !!t.data && !t.data.pending_approvals.some((a) => a.status === "pending") && !t.data.pending_questions.some((q) => q.status === "pending");
  // Dealt with, here or in its thread: it no longer needs you.
  useEffect(() => {
    if (resolved) onResolved();
  }, [resolved, onResolved]);
  const decide = useMutation({
    mutationFn: (d: { approval: string; decision: "approve" | "deny" }) =>
      call(
        api.POST("/v1/threads/{id}/approvals/{approval}", {
          params: { path: { id: threadId, approval: d.approval } },
          body: { decision: d.decision, remember: false },
        }),
      ),
    onSuccess: (_, d) => {
      notify(d.decision === "approve" ? "Approved." : "Denied.");
      void qc.invalidateQueries({ queryKey: ["thread", threadId] });
    },
    onError: (e) => notify(`Deciding: ${errorMessage(e)}`),
  });
  if (!t.data) return null;
  const approval = t.data.pending_approvals.find((a) => a.status === "pending");
  const question = t.data.pending_questions.find((q) => q.status === "pending");
  const open = (
    <Button size="xs" variant="outline" render={<Link to="/projects/$projectId/threads/$threadId" params={{ projectId: t.data.thread.project, threadId }} />}>
      Open thread
    </Button>
  );
  if (approval)
    return (
      <div className="mt-2 space-y-2 rounded-lg bg-muted/50 p-2">
        <code className="block text-xs whitespace-pre-wrap break-words">{approval.summary}</code>
        <div className="flex flex-wrap gap-1.5">
          <Button size="xs" onClick={() => decide.mutate({ approval: approval.id, decision: "approve" })} disabled={decide.isPending}>
            Approve
          </Button>
          <Button size="xs" variant="outline" onClick={() => decide.mutate({ approval: approval.id, decision: "deny" })} disabled={decide.isPending}>
            Deny
          </Button>
          {open}
        </div>
      </div>
    );
  if (question)
    return (
      <div className="mt-2 flex flex-wrap items-center gap-1.5">
        <Button size="xs" render={<Link to="/projects/$projectId/threads/$threadId" params={{ projectId: t.data.thread.project, threadId }} />}>
          Answer
        </Button>
      </div>
    );
  return <p className="mt-1.5 flex items-center gap-1 text-xs text-muted-foreground"><CheckIcon className="size-3" /> Taken care of</p>;
}

const ACTION_WORDS: Record<string, string> = {
  create_thread: "start threads",
  send_message: "message threads",
  steer_thread: "steer threads",
};

/** A grant it asked for: confirm it, or decline (§6.4). */
function GrantDecision({ org, id }: { org: string; id: string }) {
  const qc = useQueryClient();
  const grants = useQuery(grantsQuery(org));
  const g = grants.data?.find((x) => x.id === id);
  const decide = useMutation({
    mutationFn: async (confirm: boolean) => {
      if (confirm) await call(api.POST("/v1/assistant/grants/{id}/confirm", { params: { path: { id }, query: { org } } }));
      else await call(api.DELETE("/v1/assistant/grants/{id}", { params: { path: { id }, query: { org } }, parseAs: "text" }));
    },
    onSuccess: (_, confirm) => {
      notify(confirm ? "Confirmed: it may act on that follow-up." : "Declined.");
      void qc.invalidateQueries({ queryKey: ["assistant", org] });
    },
    onError: (e) => notify(friendly(e)),
  });
  if (!g) return null;
  if (g.revoked_at) return <p className="mt-1.5 text-xs text-muted-foreground">Declined</p>;
  if (g.confirmed_at) return <p className="mt-1.5 flex items-center gap-1 text-xs text-muted-foreground"><CheckIcon className="size-3" /> Confirmed until {ago(g.expires_at)}</p>;
  return (
    <div className="mt-2 space-y-2 rounded-lg bg-muted/50 p-2 text-xs">
      <p>
        It may {g.actions.map((a) => ACTION_WORDS[a] ?? a).join(" and ")} on{" "}
        {g.subjects.map((sub, i) => (
          <span key={sub}>
            {i > 0 && ", "}
            <SubjectLink subject={sub} />
          </span>
        ))}
        , only for this follow-up.
      </p>
      <div className="flex gap-1.5">
        <Button size="xs" onClick={() => decide.mutate(true)} disabled={decide.isPending}>
          Confirm
        </Button>
        <Button size="xs" variant="outline" onClick={() => decide.mutate(false)} disabled={decide.isPending}>
          Decline
        </Button>
      </div>
    </div>
  );
}

/** `thread:<id>` as a link to it; `pr:` and `project:` as words. */
function SubjectLink({ subject }: { subject: string }) {
  const [kind, value] = subject.split(/:(.*)/s);
  if (kind === "thread") return <ThreadLink id={value}>a thread</ThreadLink>;
  if (kind === "pr") return <code>{value}</code>;
  return <span>{kind === "project" ? "a project" : subject}</span>;
}

/** Lines removed and added, from `before` to `after`. */
function LineDiff({ before, after }: { before: string; after: string }) {
  const a = before.split("\n");
  const b = after.split("\n");
  // Longest common subsequence of lines: small files, so the table is fine.
  const lcs = Array.from({ length: a.length + 1 }, () => new Array<number>(b.length + 1).fill(0));
  for (let i = a.length - 1; i >= 0; i--)
    for (let j = b.length - 1; j >= 0; j--) lcs[i][j] = a[i] === b[j] ? lcs[i + 1][j + 1] + 1 : Math.max(lcs[i + 1][j], lcs[i][j + 1]);
  const rows: { sign: " " | "-" | "+"; line: string }[] = [];
  let i = 0;
  let j = 0;
  while (i < a.length || j < b.length) {
    if (i < a.length && j < b.length && a[i] === b[j]) {
      rows.push({ sign: " ", line: a[i++] });
      j++;
    } else if (j < b.length && (i >= a.length || lcs[i][j + 1] >= lcs[i + 1][j])) rows.push({ sign: "+", line: b[j++] });
    else rows.push({ sign: "-", line: a[i++] });
  }
  return (
    <pre className="max-h-48 overflow-auto rounded-md border bg-background p-1.5 font-mono text-[0.6875rem] leading-snug" aria-label="Changes">
      {rows.map((r, k) => (
        <div key={k} className={cn(r.sign === "+" && "bg-success/10 text-success-foreground", r.sign === "-" && "bg-destructive/10 text-destructive-foreground")}>
          {r.sign} {r.line}
        </div>
      ))}
    </pre>
  );
}

/** A change it proposes to your instructions (D4): accept or reject it. */
function ProposalDecision({ org, id }: { org: string; id: string }) {
  const qc = useQueryClient();
  const proposals = useQuery(proposalsQuery(org));
  const p = proposals.data?.find((x) => x.id === id);
  const decide = useMutation({
    mutationFn: (decision: "accept" | "reject") =>
      call(api.POST("/v1/assistant/proposals/{id}", { params: { path: { id }, query: { org } }, body: { decision } })),
    onSuccess: (_, d) => {
      notify(d === "accept" ? "Your instructions are updated." : "Rejected.");
      void qc.invalidateQueries({ queryKey: ["assistant", org] });
    },
    onError: (e) => notify(friendly(e)),
  });
  if (!p) return null;
  if (p.decision) return <p className="mt-1.5 text-xs text-muted-foreground">{p.decision === "accepted" ? "Accepted" : "Rejected"}</p>;
  return (
    <div className="mt-2 space-y-2 text-xs">
      <LineDiff before={p.current} after={p.content} />
      <div className="flex gap-1.5">
        <Button size="xs" onClick={() => decide.mutate("accept")} disabled={decide.isPending}>
          Accept
        </Button>
        <Button size="xs" variant="outline" onClick={() => decide.mutate("reject")} disabled={decide.isPending}>
          Reject
        </Button>
      </div>
    </div>
  );
}

/** What it's waiting for besides the time: watches, and the grants they may act on. */
function FollowUps({ org }: { org: string }) {
  const qc = useQueryClient();
  const watches = useQuery(watchesQuery(org));
  const grants = useQuery(grantsQuery(org));
  const refresh = () => void qc.invalidateQueries({ queryKey: ["assistant", org] });
  const cancel = useMutation({
    mutationFn: (id: string) => call(api.DELETE("/v1/assistant/watches/{id}", { params: { path: { id }, query: { org } }, parseAs: "text" })),
    onSuccess: refresh,
  });
  const revoke = useMutation({
    mutationFn: (id: string) => call(api.DELETE("/v1/assistant/grants/{id}", { params: { path: { id }, query: { org } }, parseAs: "text" })),
    onSuccess: refresh,
  });
  const live = (grants.data ?? []).filter((g) => g.confirmed_at && !g.revoked_at && new Date(g.expires_at).getTime() > Date.now());
  if ((watches.data ?? []).length === 0 && live.length === 0) return null;
  return (
    <div className="flex flex-col gap-2">
      {(watches.data ?? []).length > 0 && (
        <Section title="Watching">
          {watches.data!.map((w) => (
            <div key={w.id} className="rounded-lg border px-2.5 py-2 text-xs">
              <div className="flex items-center gap-2">
                <span className="min-w-0 flex-1">
                  When <SubjectLink subject={w.subject} /> {w.events.length ? w.events.join(" or ") : "changes"}
                </span>
                <Confirm
                  trigger={
                    <Button size="icon-xs" variant="ghost-muted" aria-label="Stop watching">
                      <Trash2Icon />
                    </Button>
                  }
                  title="Stop watching?"
                  description="It won't wake when this happens."
                  action="Stop"
                  onConfirm={() => cancel.mutate(w.id)}
                />
              </div>
              <p className="mt-1 line-clamp-2">{w.note}</p>
              <p className="mt-0.5 text-muted-foreground">
                until {ago(w.until)}
                {w.grant ? " · may act" : ""}
                {w.deadline ? " · with a deadline" : ""}
              </p>
            </div>
          ))}
        </Section>
      )}
      {live.length > 0 && (
        <Section title="May act on">
          {live.map((g) => (
            <div key={g.id} className="rounded-lg border px-2.5 py-2 text-xs">
              <div className="flex items-start gap-2">
                <span className="min-w-0 flex-1">“{g.request}”</span>
                <Button size="xs" variant="ghost-muted" onClick={() => revoke.mutate(g.id)}>
                  Revoke
                </Button>
              </div>
              <p className="mt-0.5 text-muted-foreground">
                {g.actions.map((a) => ACTION_WORDS[a] ?? a).join(", ")} · ends {ago(g.expires_at)}
              </p>
            </div>
          ))}
        </Section>
      )}
    </div>
  );
}

function NoticeCard({ org, notice: n, compact }: { org: string; notice: Notice; compact?: boolean }) {
  const qc = useQueryClient();
  const ref = useSeen(org, n);
  const [reason, setReason] = useState<string | null>(null);
  const refresh = () => void qc.invalidateQueries({ queryKey: ["assistant", org] });
  const feedback = useMutation({
    mutationFn: (fb: { feedback: "useful" | "not_useful"; note?: string }) =>
      call(api.POST("/v1/assistant/notices/{id}/feedback", { params: { path: { id: n.id }, query: { org } }, body: fb, parseAs: "text" })),
    onSuccess: refresh,
  });
  const mark = useMutation({
    mutationFn: (read: boolean) =>
      call(
        read
          ? api.POST("/v1/assistant/notices/{id}/read", { params: { path: { id: n.id }, query: { org } }, parseAs: "text" })
          : api.POST("/v1/assistant/notices/{id}/unread", { params: { path: { id: n.id }, query: { org } }, parseAs: "text" }),
      ),
    onSuccess: refresh,
  });
  const subject = n.links.find((l) => l.kind === "thread" || l.kind === "run");
  const grant = n.links.find((l) => l.kind === "grant");
  const proposal = n.links.find((l) => l.kind === "proposal");
  const unread = !n.read_at;
  const { mutate: markAs } = mark;
  const resolve = useCallback(() => {
    if (unread) markAs(true);
  }, [unread, markAs]);
  const isNew = unread || newThisVisit.has(n.id);
  return (
    <div
      ref={ref}
      className={cn(
        "rounded-lg border px-2.5 py-2",
        n.kind !== "message" && unread ? "border-destructive/40" : isNew && "border-primary/50 bg-primary/4",
      )}
    >
      <div className="flex items-start gap-2">
        {isNew && <span className="mt-1.5 size-2 shrink-0 rounded-full bg-primary" aria-label="New" />}
        <span className="min-w-0 flex-1 font-medium">{n.title}</span>
        {n.kind === "approval" && <Badge variant="error">Approval</Badge>}
        {n.kind === "question" && <Badge variant="error">Question</Badge>}
        {n.kind === "message" && n.urgency === "high" && <Badge variant="warning">Urgent</Badge>}
      </div>
      {n.body && (
        <div className={cn("mt-1 text-muted-foreground [&_.chat-markdown]:text-sm [&_.chat-markdown]:text-muted-foreground", compact && "line-clamp-3")}>
          <Markdown text={n.body} />
        </div>
      )}
      {grant ? (
        <GrantDecision org={org} id={grant.id} />
      ) : proposal ? (
        <ProposalDecision org={org} id={proposal.id} />
      ) : (
        n.kind !== "message" && subject && <Pending threadId={subject.id} onResolved={resolve} />
      )}
      {!compact && n.memory.length > 0 && <ReliedOn paths={n.memory} />}
      {!compact && (n.links.length > 0 || n.run) && (
        <div className="mt-1.5 flex flex-wrap gap-x-3 gap-y-1 text-xs">
          {n.links
            .filter((l) => l.kind === "thread" || l.kind === "run")
            .map((l) => (
              <ThreadLink key={l.id} id={l.id}>
                {l.title || (l.kind === "run" ? "The run" : "The thread")}
              </ThreadLink>
            ))}
          {n.run && (
            <ThreadLink id={n.run} className="text-muted-foreground">
              Why it told you
            </ThreadLink>
          )}
        </div>
      )}
      {!compact && (
        <div className="mt-1.5 flex items-center gap-1 text-xs text-muted-foreground">
          <span className="flex-1">{ago(n.created_at)}</span>
          <Button
            size="icon-xs"
            variant="ghost-muted"
            aria-label={unread ? "Mark read" : "Mark unread"}
            title={unread ? "Mark read" : "Mark unread"}
            onClick={() => mark.mutate(unread)}
          >
            {unread ? <CheckIcon /> : <MailIcon />}
          </Button>
          <Button
            size="icon-xs"
            variant={n.feedback === "useful" ? "secondary" : "ghost-muted"}
            aria-label="Useful"
            aria-pressed={n.feedback === "useful"}
            onClick={() => feedback.mutate({ feedback: "useful" })}
          >
            <ThumbsUpIcon />
          </Button>
          <Button
            size="icon-xs"
            variant={n.feedback === "not_useful" ? "secondary" : "ghost-muted"}
            aria-label="Not useful"
            aria-pressed={n.feedback === "not_useful"}
            onClick={() => {
              feedback.mutate({ feedback: "not_useful" });
              setReason("");
            }}
          >
            <ThumbsDownIcon />
          </Button>
        </div>
      )}
      {reason !== null && (
        <form
          className="mt-1.5 flex gap-1.5"
          onSubmit={(e) => {
            e.preventDefault();
            if (reason.trim()) feedback.mutate({ feedback: "not_useful", note: reason.trim() });
            setReason(null);
          }}
        >
          <Input size="sm" autoFocus placeholder="What should it skip next time? (optional)" value={reason} onChange={(e) => setReason(e.target.value)} />
          <Button size="sm" variant="outline" type="submit">
            {reason.trim() ? "Send" : "Skip"}
          </Button>
        </form>
      )}
    </div>
  );
}

function Runs({ org }: { org: string }) {
  const runs = useQuery(runsQuery(org));
  const [open, setOpen] = useState(false);
  const [shown, setShown] = useState(10);
  const list = runs.data ?? [];
  const failed = list.filter((r) => r.status === "failed").length;
  return (
    <section className="flex flex-col gap-2" aria-label="Runs">
      <Button size="xs" variant="ghost-muted" className="justify-start px-0" aria-expanded={open} onClick={() => setOpen((o) => !o)}>
        {open ? "Hide runs" : `Runs (${list.length})`}
        {!open && failed > 0 && <Badge variant="error">{failed} failed</Badge>}
      </Button>
      {open &&
        (list.length === 0 ? (
          <p className="text-muted-foreground">No runs yet. One starts when a thread of yours finishes, fails or waits on you, or a timer fires.</p>
        ) : (
          <>
            {list.slice(0, shown).map((r) => (
              <RunCard key={r.thread} run={r} />
            ))}
            {list.length > shown && (
              <Button size="xs" variant="ghost-muted" onClick={() => setShown((s) => s + 10)}>
                Show more
              </Button>
            )}
          </>
        ))}
    </section>
  );
}

function RunCard({ run: r }: { run: Run }) {
  const failed = r.status === "failed";
  return (
    <div className={cn("rounded-lg border px-2.5 py-2", failed && "border-destructive/40")}>
      <div className="flex items-center gap-2">
        <ThreadLink id={r.thread} className="min-w-0 flex-1 truncate font-medium text-foreground">
          {r.title}
        </ThreadLink>
        <span className="text-xs text-muted-foreground">{ago(r.created_at)}</span>
      </div>
      <div className={cn("mt-1 text-xs", failed ? "text-destructive-foreground" : "text-muted-foreground")}>
        {STATUS_LABEL[r.status] ?? r.status}
        {" · "}
        {r.notices === 0 ? "stayed quiet" : `told you ${r.notices} thing${r.notices === 1 ? "" : "s"}`}
        {failed && (
          <>
            {" · "}
            <ThreadLink id={r.thread}>see why</ThreadLink>
          </>
        )}
      </div>
      {r.woke_on.length > 0 && (
        <ul className="mt-1 list-disc ps-4 text-xs text-muted-foreground">
          {r.woke_on.map((w) => (
            <li key={w.id}>{w.summary}</li>
          ))}
        </ul>
      )}
    </div>
  );
}

// Memory

/** The versions of each file you've looked at, so a change of its shows. */
function useSeenVersions(org: string, files: MemoryEntry[] | undefined) {
  const key = `anastro.assistant.memory.${org}`;
  const [seen, setSeen] = useState<Record<string, number> | null>(() => {
    try {
      const raw = localStorage.getItem(key);
      return raw ? (JSON.parse(raw) as Record<string, number>) : null;
    } catch {
      return null;
    }
  });
  // The first visit takes what's there as seen.
  useEffect(() => {
    if (seen || !files) return;
    const all = Object.fromEntries(files.map((f) => [f.path, f.version]));
    setSeen(all);
    localStorage.setItem(key, JSON.stringify(all));
  }, [seen, files, key]);
  const look = (path: string, version: number) => {
    const next = { ...seen, [path]: version };
    setSeen(next);
    localStorage.setItem(key, JSON.stringify(next));
  };
  const changed = (f: MemoryEntry) => !!seen && (seen[f.path] ?? 0) < f.version;
  return { look, changed };
}

const slugOf = (name: string) =>
  name
    .trim()
    .toLowerCase()
    .replace(/\.md$/, "")
    .replace(/^(notes|tasks)\//, "")
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 64);

const GROUPS: [string, (p: string) => boolean][] = [
  ["About you", (p) => p === "instructions.md" || p === "user.md"],
  ["Tasks", (p) => p.startsWith("tasks/")],
  ["Notes", (p) => p.startsWith("notes/")],
];

const fileLabel = (path: string) =>
  path === "instructions.md" ? "Your instructions" : path === "user.md" ? "About you" : path.replace(/^(tasks|notes)\//, "").replace(/\.md$/, "").replace(/-/g, " ");

function Memory({ org, focus }: { org: string; focus?: { path: string } }) {
  const qc = useQueryClient();
  const list = useQuery(memoryQuery(org));
  const [open, setOpen] = useState<string | undefined>(focus?.path);
  useEffect(() => {
    if (focus) setOpen(focus.path);
  }, [focus]);
  const [name, setName] = useState("");
  const { look, changed } = useSeenVersions(org, list.data);
  const files = list.data ?? [];
  const paths = files.map((f) => f.path);
  const shown = ["instructions.md", ...paths.filter((p) => p !== "instructions.md")];
  const refresh = () => void qc.invalidateQueries({ queryKey: memoryQuery(org).queryKey });
  const toggle = (path: string) => {
    const f = files.find((x) => x.path === path);
    if (f) look(path, f.version);
    setOpen(open === path ? undefined : path);
  };
  return (
    <div className="flex flex-col gap-4">
      <p className="text-xs text-muted-foreground">
        What it remembers between runs. Your instructions are yours alone; it keeps the rest, and you can change or delete any of it.
      </p>
      {list.isPending ? (
        <Rows n={3} />
      ) : (
        GROUPS.map(([title, test]) => {
          const group = shown.filter(test);
          if (group.length === 0) return null;
          return (
            <section key={title} className="flex flex-col gap-1.5" aria-label={title}>
              <h3 className="text-xs font-medium text-muted-foreground">{title}</h3>
              {group.map((path) => {
                const f = files.find((x) => x.path === path);
                return (
                  <div key={path} className="rounded-lg border">
                    <button
                      type="button"
                      aria-expanded={open === path}
                      className="flex w-full items-center gap-2 px-2.5 py-1.5 text-left"
                      onClick={() => toggle(path)}
                    >
                      <span className="shrink-0 font-medium capitalize">{fileLabel(path)}</span>
                      {f && changed(f) && (
                        <Badge size="sm" variant="info">
                          updated
                        </Badge>
                      )}
                      <span className="min-w-0 flex-1 truncate text-xs text-muted-foreground">
                        {f ? f.summary : path === "instructions.md" ? "How you want it to behave" : "Empty"}
                      </span>
                    </button>
                    {open === path && (
                      <MemoryEditor
                        org={org}
                        path={path}
                        onSaved={(v) => {
                          look(path, v);
                          refresh();
                        }}
                        onDeleted={() => {
                          setOpen(undefined);
                          refresh();
                        }}
                      />
                    )}
                  </div>
                );
              })}
            </section>
          );
        })
      )}
      <form
        className="flex gap-1.5"
        onSubmit={(e) => {
          e.preventDefault();
          const slug = slugOf(name);
          if (!slug) return;
          setOpen(`notes/${slug}.md`);
          setName("");
        }}
      >
        <Input size="sm" placeholder="New note, e.g. deploys" aria-label="New note name" value={name} onChange={(e) => setName(e.target.value)} />
        <Button size="sm" variant="outline" type="submit" disabled={!slugOf(name)}>
          <PlusIcon /> Add
        </Button>
      </form>
      {open && !shown.includes(open) && (
        <div className="rounded-lg border">
          <div className="px-2.5 py-1.5 font-medium capitalize">{fileLabel(open)}</div>
          <MemoryEditor
            org={org}
            path={open}
            onSaved={(v) => {
              look(open, v);
              refresh();
            }}
            onDeleted={() => setOpen(undefined)}
          />
        </div>
      )}
    </div>
  );
}

function MemoryEditor({ org, path, onSaved, onDeleted }: { org: string; path: string; onSaved(version: number): void; onDeleted(): void }) {
  const [text, setText] = useState<string>();
  const [conflict, setConflict] = useState(false);
  const [history, setHistory] = useState(false);
  const dirty = text !== undefined;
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
    // While you aren't editing it, it follows the assistant's changes.
    refetchInterval: dirty ? false : 10_000,
  });
  const value = text ?? file.data?.content ?? "";
  const save = useMutation({
    mutationFn: (expected: number) =>
      call(api.PUT("/v1/assistant/memory/file", { params: { query: { org, path } }, body: { content: value, expected_version: expected } })),
    onSuccess: (f) => {
      setText(undefined);
      setConflict(false);
      void file.refetch();
      onSaved(f.version);
      notify("Saved.");
    },
    onError: (e) => {
      if (e instanceof ApiError && e.status === 409) {
        setConflict(true);
        void file.refetch();
      }
    },
  });
  const remove = useMutation({
    mutationFn: () => call(api.DELETE("/v1/assistant/memory/file", { params: { query: { org, path } }, parseAs: "text" })),
    onSuccess: () => {
      void file.refetch();
      onDeleted();
    },
  });
  if (file.isPending) return <Rows n={2} />;
  const by = file.data?.updated_by === "user" ? "you" : "your assistant";
  return (
    <div className="flex flex-col gap-1.5 border-t p-2">
      <Textarea
        className="min-h-40 font-mono text-xs"
        value={value}
        aria-label={fileLabel(path)}
        placeholder={path === "instructions.md" ? "For example: Don't tell me about dependabot PRs. Keep the morning brief under five lines." : undefined}
        onChange={(e) => setText(e.target.value)}
      />
      {conflict && (
        <div className="space-y-1.5 rounded-lg border border-warning/40 bg-warning/8 p-2 text-xs" role="alert">
          <p>Your assistant changed this file while you were editing it.</p>
          <div className="flex flex-wrap gap-1.5">
            <Button size="xs" variant="outline" onClick={() => { setText(undefined); setConflict(false); }}>
              Use its version
            </Button>
            <Button size="xs" onClick={() => save.mutate(file.data?.version ?? 0)} disabled={save.isPending}>
              Keep mine
            </Button>
          </div>
        </div>
      )}
      {(save.isError && !conflict) || remove.isError ? <p className="text-xs text-destructive-foreground">{friendly(save.error ?? remove.error)}</p> : null}
      <div className="flex items-center gap-1.5 text-xs text-muted-foreground">
        <span className="flex-1">{file.data ? `Changed by ${by} ${ago(file.data.updated_at)}` : "New"}</span>
        {file.data && (
          <Button size="xs" variant="ghost-muted" aria-expanded={history} onClick={() => setHistory((h) => !h)}>
            <HistoryIcon /> History
          </Button>
        )}
        {file.data && (
          <Confirm
            trigger={
              <Button size="xs" variant="ghost-muted" disabled={remove.isPending}>
                <Trash2Icon /> Delete
              </Button>
            }
            title={`Delete ${fileLabel(path)}?`}
            description="It forgets what's in it. You can restore it from its history for 30 days."
            action="Delete"
            onConfirm={() => remove.mutate()}
          />
        )}
        <Button size="xs" onClick={() => save.mutate(file.data?.version ?? 0)} disabled={save.isPending || !dirty || conflict}>
          Save
        </Button>
      </div>
      {history && file.data && <Revisions org={org} path={path} onRestore={(content) => setText(content)} />}
    </div>
  );
}

function Revisions({ org, path, onRestore }: { org: string; path: string; onRestore(content: string): void }) {
  const revisions = useQuery({
    queryKey: ["assistant", org, "memory", path, "revisions"],
    queryFn: () => call(api.GET("/v1/assistant/memory/revisions", { params: { query: { org, path } } })),
  });
  if (revisions.isPending) return <Rows n={2} />;
  const list = (revisions.data ?? []).filter((r) => r.previous != null);
  if (list.length === 0) return <p className="text-xs text-muted-foreground">No earlier versions.</p>;
  return (
    <ul className="space-y-1 rounded-lg bg-muted/40 p-2 text-xs" aria-label="Earlier versions">
      {list.map((r) => (
        <li key={r.id} className="flex items-center gap-2">
          <span className="flex-1 text-muted-foreground">
            Before {r.changed_by === "user" ? "your" : "its"} change {ago(r.changed_at)}
          </span>
          <Button size="xs" variant="ghost-muted" onClick={() => onRestore(r.previous ?? "")}>
            Restore
          </Button>
        </li>
      ))}
    </ul>
  );
}

// Timers

type Repeat = "minutes" | "hours" | "daily" | "weekdays";

/** A schedule's parts, from its `every`. */
function parseEvery(every: string | null | undefined): { repeat: Repeat; n: string; at: string } {
  const m = /^every (\d+)\s*(m|h)$/.exec(every ?? "");
  if (m) return { repeat: m[2] === "h" ? "hours" : "minutes", n: m[1], at: "09:00" };
  const d = /^(daily|weekdays) (\d\d:\d\d)$/.exec(every ?? "");
  if (d) return { repeat: d[1] as Repeat, n: "4", at: d[2] };
  return { repeat: "hours", n: "4", at: "09:00" };
}

export function everyOf(repeat: Repeat, n: string, at: string): string | Error {
  if (repeat === "daily" || repeat === "weekdays") return /^\d\d:\d\d$/.test(at) ? `${repeat} ${at}` : new Error("Pick a time of day.");
  const k = Math.round(Number(n));
  if (!Number.isFinite(k) || k < 1) return new Error("Pick how many.");
  if (repeat === "minutes" && k < 5) return new Error("A timer can repeat at most every 5 minutes.");
  return `every ${k}${repeat === "hours" ? "h" : "m"}`;
}

function ScheduleFields({ value, onChange }: { value: { repeat: Repeat; n: string; at: string }; onChange(v: { repeat: Repeat; n: string; at: string }): void }) {
  return (
    <div className="flex flex-wrap items-center gap-1.5">
      <select
        aria-label="Repeats"
        className="h-7 rounded-md border bg-background px-1.5 text-xs"
        value={value.repeat}
        onChange={(e) => onChange({ ...value, repeat: e.target.value as Repeat })}
      >
        <option value="hours">Every few hours</option>
        <option value="minutes">Every few minutes</option>
        <option value="daily">Every day at</option>
        <option value="weekdays">Weekdays at</option>
      </select>
      {value.repeat === "hours" || value.repeat === "minutes" ? (
        <>
          <Input size="sm" type="number" min={1} className="w-16" aria-label="How many" value={value.n} onChange={(e) => onChange({ ...value, n: e.target.value })} />
          <span className="text-xs text-muted-foreground">{value.repeat}</span>
        </>
      ) : (
        <Input size="sm" type="time" className="w-28" aria-label="Time of day" value={value.at} onChange={(e) => onChange({ ...value, at: e.target.value })} />
      )}
    </div>
  );
}

/** Tomorrow at 09:00 here, as a `datetime-local` value. */
function tomorrowNine(): string {
  const d = new Date(Date.now() + 86_400_000);
  d.setHours(9, 0, 0, 0);
  const p = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}T09:00`;
}

function Timers({ org, assistant }: { org: string; assistant: Assistant }) {
  const qc = useQueryClient();
  const list = useQuery(timersQuery(org));
  const [note, setNote] = useState("");
  const [mode, setMode] = useState<"once" | "repeats">("once");
  const [at, setAt] = useState(tomorrowNine);
  const [schedule, setSchedule] = useState(() => parseEvery(null));
  const [problem, setProblem] = useState<string>();
  const refresh = () => {
    void qc.invalidateQueries({ queryKey: timersQuery(org).queryKey });
    void qc.invalidateQueries({ queryKey: assistantQuery(org).queryKey });
  };
  const browserTz = Intl.DateTimeFormat().resolvedOptions().timeZone;
  const add = useMutation({
    mutationFn: () => {
      if (mode === "once") {
        const t = new Date(at);
        if (Number.isNaN(t.getTime())) throw new Error("Pick a date and time.");
        if (t.getTime() < Date.now() + 60_000) throw new Error("Pick a time at least a minute from now.");
        return call(api.POST("/v1/assistant/timers", { params: { query: { org } }, body: { note, at: t.toISOString() } }));
      }
      const every = everyOf(schedule.repeat, schedule.n, schedule.at);
      if (every instanceof Error) throw every;
      return call(api.POST("/v1/assistant/timers", { params: { query: { org } }, body: { note, every } }));
    },
    onSuccess: () => {
      setNote("");
      setProblem(undefined);
      refresh();
    },
    onError: (e) => setProblem(friendly(e)),
  });
  const timers = list.data ?? [];
  return (
    <div className="flex flex-col gap-2">
      <FollowUps org={org} />
      {list.isPending ? (
        <Rows n={2} />
      ) : timers.length === 0 ? (
        <p className="text-muted-foreground">No timers. Ask it in the chat to follow something up, or add one here.</p>
      ) : (
        timers.map((t) => <TimerCard key={t.id} org={org} timer={t} timezone={assistant.timezone} onChange={refresh} />)
      )}
      <form
        className="flex flex-col gap-2 rounded-lg border border-dashed p-2"
        onSubmit={(e) => {
          e.preventDefault();
          add.mutate();
        }}
      >
        <div className="text-xs font-medium text-muted-foreground">New timer</div>
        <Textarea className="min-h-14 text-xs" placeholder="What should it do when it fires? e.g. Check whether the deploy finished" value={note} onChange={(e) => setNote(e.target.value)} aria-label="What to do" />
        <div className="flex gap-1" role="radiogroup" aria-label="When">
          {(["once", "repeats"] as const).map((m) => (
            <Button key={m} type="button" role="radio" aria-checked={mode === m} size="xs" variant={mode === m ? "secondary" : "ghost-muted"} onClick={() => setMode(m)}>
              {m === "once" ? "Once" : "Repeats"}
            </Button>
          ))}
        </div>
        {mode === "once" ? (
          <div className="space-y-1">
            <Input size="sm" type="datetime-local" value={at} onChange={(e) => setAt(e.target.value)} aria-label="When it fires" />
            {browserTz !== assistant.timezone && <p className="text-xs text-muted-foreground">In your browser's time ({browserTz}).</p>}
          </div>
        ) : (
          <div className="space-y-1">
            <ScheduleFields value={schedule} onChange={setSchedule} />
            <p className="text-xs text-muted-foreground">Times are in {assistant.timezone}.</p>
          </div>
        )}
        {problem && <p className="text-xs text-destructive-foreground">{problem}</p>}
        <Button size="xs" type="submit" disabled={!note.trim() || add.isPending}>
          <PlusIcon /> Add timer
        </Button>
      </form>
    </div>
  );
}

function TimerCard({ org, timer: t, timezone, onChange }: { org: string; timer: Timer; timezone: string; onChange(): void }) {
  const [editing, setEditing] = useState(false);
  const [note, setNote] = useState(t.note);
  const [schedule, setSchedule] = useState(() => parseEvery(t.every));
  const [problem, setProblem] = useState<string>();
  const label = timerLabel(t);
  const patch = useMutation({
    mutationFn: (body: components["schemas"]["UpdateTimer"]) =>
      call(api.PATCH("/v1/assistant/timers/{id}", { params: { path: { id: t.id }, query: { org } }, body })),
    onSuccess: () => {
      setEditing(false);
      setProblem(undefined);
      onChange();
    },
    onError: (e) => setProblem(friendly(e)),
  });
  const cancel = useMutation({
    mutationFn: () => call(api.DELETE("/v1/assistant/timers/{id}", { params: { path: { id: t.id }, query: { org } }, parseAs: "text" })),
    onSuccess: onChange,
  });
  const origin = t.created_by.startsWith("thread:") ? t.created_by.slice("thread:".length) : null;
  return (
    <div className={cn("rounded-lg border px-2.5 py-2", !t.enabled && "opacity-70")}>
      <div className="flex items-center gap-2">
        <span className="min-w-0 flex-1 truncate font-medium">{label}</span>
        {t.kind === "schedule" && (
          <Switch checked={t.enabled} onCheckedChange={() => patch.mutate({ enabled: !t.enabled })} aria-label={`${label} on`} />
        )}
        <Button size="icon-xs" variant="ghost-muted" aria-label={`Edit ${label}`} aria-expanded={editing} onClick={() => setEditing((e) => !e)}>
          <PencilIcon />
        </Button>
        <Confirm
          trigger={
            <Button size="icon-xs" variant="ghost-muted" aria-label={`Delete ${label}`}>
              <Trash2Icon />
            </Button>
          }
          title={`Delete ${label}?`}
          description="It won't fire again."
          action="Delete"
          onConfirm={() => cancel.mutate()}
        />
      </div>
      <div className="mt-0.5 text-xs text-muted-foreground">
        {scheduleLabel(t.every)} · {t.enabled ? `next ${when(t.next_fire_at, timezone)} (${ago(t.next_fire_at)})` : "off"} ·{" "}
        {t.created_by === "user" ? (
          "set by you"
        ) : origin ? (
          <>
            set by your assistant <ThreadLink id={origin}>here</ThreadLink>
          </>
        ) : (
          "set by your assistant"
        )}
      </div>
      {editing ? (
        <form
          className="mt-1.5 space-y-1.5"
          onSubmit={(e) => {
            e.preventDefault();
            const body: components["schemas"]["UpdateTimer"] = { note };
            if (t.kind === "schedule") {
              const every = everyOf(schedule.repeat, schedule.n, schedule.at);
              if (every instanceof Error) return setProblem(every.message);
              body.every = every;
            }
            patch.mutate(body);
          }}
        >
          <Textarea className="min-h-14 text-xs" value={note} onChange={(e) => setNote(e.target.value)} aria-label="What to do" />
          {t.kind === "schedule" && <ScheduleFields value={schedule} onChange={setSchedule} />}
          {problem && <p className="text-xs text-destructive-foreground">{problem}</p>}
          <div className="flex gap-1.5">
            <Button size="xs" type="submit" disabled={patch.isPending || !note.trim()}>
              Save
            </Button>
            <Button size="xs" variant="ghost-muted" type="button" onClick={() => setEditing(false)}>
              Cancel
            </Button>
          </div>
        </form>
      ) : (
        <p className="mt-1 line-clamp-3 text-xs" title={t.note}>
          {t.note}
        </p>
      )}
    </div>
  );
}
