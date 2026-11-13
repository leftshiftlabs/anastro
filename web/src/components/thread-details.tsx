// The thread details card, as T3 Code's ThreadDetailsPanel, ThreadDetailsCard,
// ThreadDetailsSection, ThreadDetailsUsage and ThreadDetailsItemsMenu (MIT;
// see THIRD_PARTY_NOTICES.md): from the header, or mod+Shift+B, what the
// thread changed, where it came from and what forked from it, what its model
// calls used and how full its context is. Right-click it to choose what shows.
import { useQueries, useQuery } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { BotIcon, CornerLeftUpIcon, FileDiffIcon, GitForkIcon, MessageSquareIcon, MessagesSquareIcon, SlidersHorizontalIcon, SquareMenuIcon } from "lucide-react";
import { type ReactNode, useEffect, useMemo, useState } from "react";
import { machineDiffQuery, sideChatsQuery, subagentsQuery, threadQuery, threadsQuery } from "@/api/queries";
import type { Machine, Subagent, ThreadDetail, ThreadEntry } from "@/api/types";
import { callsRange, machineCalls } from "@/lib/diff-scopes";
import { fmt } from "@/lib/inference";
import { matches, shortcutLabel } from "@/lib/keybindings";
import { detailsVisibility, setDetailsItem, THREAD_DETAILS_ITEMS, updateSettings, useSettings } from "@/lib/settings";
import { useUi } from "@/lib/store";
import { changedFiles, summarizeTurnDiffStats } from "@/lib/turn-diff-tree";
import { cn } from "@/lib/utils";
import type { ContextUsage } from "./chat/context-meter";
import { ProviderIcon } from "./chat/provider-icon";
import { useProvider } from "./chat/subagents";
import { DiffStatLabel } from "./diff-panel";
import { Menu, MenuCheckboxItem, MenuGroup, MenuGroupLabel, MenuItem, MenuPopup, MenuSeparator } from "./ui/menu";
import { Popover, PopoverPopup, PopoverTrigger } from "./ui/popover";
import { Toggle } from "./ui/toggle";
import { Tooltip, TooltipPopup, TooltipTrigger } from "./ui/tooltip";

const ROW =
  "flex h-8 w-full min-w-0 cursor-pointer items-center justify-start gap-2.5 rounded-lg px-2.5 text-left text-[13px] font-medium text-foreground/80 outline-none hover:bg-black/[0.035] focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring dark:hover:bg-white/[0.08]";
const ICON = "size-4 shrink-0 text-muted-foreground";

function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section
      aria-label={title}
      className="px-2 pt-2 pb-2.5 has-[>div:last-child:empty]:hidden border-border/65 [section:not(:has(>div:last-child:empty))~&]:border-t"
    >
      <div className="mb-1 flex min-h-8 min-w-0 items-center px-2.5">
        <h3 className="min-w-0 truncate text-2xs font-medium text-muted-foreground select-none">{title}</h3>
      </div>
      <div className="flex flex-col">{children}</div>
    </section>
  );
}

/** What the thread changed on each machine, from its first committing call to its last. */
function Changes({ entries, machines }: { entries: readonly ThreadEntry[]; machines: Machine[] }) {
  const inspectDiff = useUi((s) => s.inspectDiff);
  const ranges = useMemo(
    () => machines.flatMap((m) => {
      const r = callsRange(machineCalls(entries, m));
      return r ? [{ machine: m, ...r }] : [];
    }),
    [entries, machines],
  );
  const diffs = useQueries({ queries: ranges.map((r) => machineDiffQuery(r.machine.id, r.from, r.to)) });
  return ranges.map((r, i) => {
    const d = diffs[i]?.data;
    const files = d ? changedFiles(d) : [];
    const stat = summarizeTurnDiffStats(files);
    return (
      <button key={r.machine.id} type="button" className={ROW} onClick={() => inspectDiff(r.machine.id, { from: r.from, to: r.to })}>
        <FileDiffIcon className={ICON} aria-hidden />
        <span className="min-w-0 flex-1 truncate">
          {d ? `${files.length} ${files.length === 1 ? "file" : "files"} changed` : "Changes"}
          {machines.length > 1 && <span className="ml-1.5 font-mono text-xs text-muted-foreground">{r.machine.name}</span>}
        </span>
        {d && <DiffStatLabel additions={stat.additions} deletions={stat.deletions} layout="inline" className="text-xs" />}
      </button>
    );
  });
}

/** The thread it was forked from or whose agent started it, its sub-agents, and the threads forked from it (T3 Code's lineage). */
function Lineage({ thread: t }: { thread: ThreadDetail["thread"] }) {
  const navigate = useNavigate();
  const parent = useQuery({ ...threadQuery(t.forked_from ?? ""), enabled: !!t.forked_from });
  const agent = useQuery({ ...threadQuery(t.spawned_by ?? ""), enabled: !!t.spawned_by });
  const forks = (useQuery(threadsQuery(t.project)).data ?? []).filter((x) => x.forked_from === t.id);
  const subs = useQuery(subagentsQuery(t.id)).data ?? [];
  const open = (project: string, id: string) => void navigate({ to: "/projects/$projectId/threads/$threadId", params: { projectId: project, threadId: id } });
  return (
    <>
      {t.spawned_by && (
        <button type="button" className={ROW} onClick={() => open(agent.data?.thread.project ?? t.project, t.spawned_by!)}>
          <CornerLeftUpIcon className={ICON} aria-hidden />
          <span className="min-w-0 flex-1 truncate">{agent.data?.thread.title || "Parent thread"}</span>
          <span className="text-xs text-muted-foreground">Parent agent</span>
        </button>
      )}
      {subs.map((s) => (
        <button key={s.thread.id} type="button" className={ROW} onClick={() => open(s.thread.project, s.thread.id)}>
          <SubagentMark sub={s} />
          <span className="min-w-0 flex-1 truncate">{s.thread.title || "Sub-agent"}</span>
          <span className={cn("text-xs", s.status === "failed" ? "text-destructive-foreground" : "text-muted-foreground")}>
            Subagent · {lineageStatus(s.status)}
          </span>
        </button>
      ))}
      {t.forked_from && (
        <button type="button" className={ROW} onClick={() => open(parent.data?.thread.project ?? t.project, t.forked_from!)}>
          <MessageSquareIcon className={ICON} aria-hidden />
          <span className="min-w-0 flex-1 truncate">{parent.data?.thread.title || "Parent thread"}</span>
          <span className="text-xs text-muted-foreground">Forked from</span>
        </button>
      )}
      {forks.map((f) => (
        <button key={f.id} type="button" className={ROW} onClick={() => open(f.project, f.id)}>
          <GitForkIcon className={ICON} aria-hidden />
          <span className="min-w-0 flex-1 truncate">{f.title || "Untitled"}</span>
          <span className="text-xs text-muted-foreground">Fork</span>
        </button>
      ))}
    </>
  );
}

/** T3 Code's lineage status labels. */
function lineageStatus(s: Subagent["status"]): string {
  return s === "running" ? "Running" : s === "waiting" ? "Waiting" : s === "done" ? "Done" : s === "failed" ? "Failed" : "Stopped";
}

/** A sub-agent's provider mark, with its status dot. */
function SubagentMark({ sub }: { sub: Subagent }) {
  const p = useProvider(sub.thread.model);
  const dot =
    sub.status === "running" || sub.status === "waiting" ? "bg-info" : sub.status === "done" ? "bg-success" : sub.status === "failed" ? "bg-destructive" : "bg-muted-foreground/50";
  return (
    <span className="relative flex shrink-0">
      {p.kind ? <ProviderIcon kind={p.kind} label={p.label} className={ICON} /> : <BotIcon className={ICON} aria-hidden />}
      <span aria-hidden className={cn("absolute -right-0.5 -bottom-0.5 size-1.5 rounded-full", dot)} />
    </span>
  );
}

/** The thread's side chats (§14.14), newest first, each opening in its panel tab. */
function SideChats({ thread }: { thread: string }) {
  const chats = useQuery(sideChatsQuery(thread)).data ?? [];
  const openSideChat = useUi((s) => s.openSideChat);
  return chats.map((c) => (
    <button key={c.id} type="button" className={ROW} onClick={() => openSideChat(c.id)}>
      <MessagesSquareIcon className={ICON} aria-hidden />
      <span className="min-w-0 flex-1 truncate">{c.title || "Side chat"}</span>
      {(c.status === "running" || c.status === "starting" || c.status === "waiting") && <span className="text-xs text-muted-foreground">{c.status === "waiting" ? "Waiting" : "Working"}</span>}
    </button>
  ));
}

/** One label, hairline and value row (T3 Code's UsageRow). */
function UsageRow({ label, fill, value, tooltip }: { label: string; fill: number | null; value: string; tooltip: ReactNode }) {
  const tone = fill === null ? null : fill >= 90 ? "error" : fill >= 80 ? "warning" : null;
  return (
    <Tooltip>
      <TooltipTrigger
        render={
          <div
            tabIndex={0}
            aria-label={`${label}: ${value}`}
            className="col-span-3 grid h-6 cursor-default grid-cols-subgrid items-center rounded-lg px-2.5 outline-none hover:bg-black/[0.035] focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring dark:hover:bg-white/[0.08]"
          />
        }
      >
        <span className="max-w-28 truncate text-muted-foreground">{label}</span>
        {fill !== null ? (
          <span className="relative h-[3px] rounded-full bg-muted-foreground/30 dark:bg-muted-foreground/20">
            {fill > 0 && (
              <span
                className={cn("absolute inset-y-0 left-0 rounded-full", tone === "error" ? "bg-error" : tone === "warning" ? "bg-warning" : "bg-muted-foreground")}
                style={{ width: `max(${Math.min(100, fill)}%, 6px)` }}
              />
            )}
          </span>
        ) : null}
        <span
          className={cn(
            "text-end font-medium tabular-nums",
            fill === null && "col-span-2",
            tone === "error" ? "text-error-foreground" : tone === "warning" ? "text-warning-foreground" : fill === null ? "text-muted-foreground" : "text-foreground/80",
          )}
        >
          {value}
        </span>
      </TooltipTrigger>
      <TooltipPopup side="left" sideOffset={16}>
        <div className="flex flex-col gap-0.5">{tooltip}</div>
      </TooltipPopup>
    </Tooltip>
  );
}

/** Choose what the card shows; the card's right-click and Settings share it (T3 Code's ThreadDetailsItemsMenuItems). */
export function ThreadDetailsItemsMenuItems() {
  const choices = useSettings((s) => s.threadDetailsItems);
  const visible = detailsVisibility(choices);
  return (
    <>
      <MenuGroup>
        <MenuGroupLabel>Show in thread details</MenuGroupLabel>
        {THREAD_DETAILS_ITEMS.map((item) => (
          <MenuCheckboxItem
            key={item.id}
            checked={visible[item.id]}
            onCheckedChange={(on) => updateSettings({ threadDetailsItems: setDetailsItem(useSettings.getState().threadDetailsItems, item.id, !!on) })}
          >
            {item.label}
          </MenuCheckboxItem>
        ))}
      </MenuGroup>
      <MenuSeparator />
      <MenuItem disabled={Object.keys(choices).length === 0} onClick={() => updateSettings({ threadDetailsItems: {} })}>
        Reset to default
      </MenuItem>
    </>
  );
}

/** The header's toggle and the card it opens. */
export function ThreadDetails({
  detail: d,
  entries,
  machines,
  context,
}: {
  detail: ThreadDetail;
  entries: readonly ThreadEntry[];
  machines: Machine[];
  context?: ContextUsage;
}) {
  const [open, setOpen] = useState(false);
  const [menu, setMenu] = useState<{ x: number; y: number } | null>(null);
  const visible = detailsVisibility(useSettings((s) => s.threadDetailsItems));
  const t = d.thread;

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.repeat || !matches("thread.details", e)) return;
      if (e.target instanceof Element && e.target.closest("[data-terminal-id]")) return;
      e.preventDefault();
      setOpen((o) => !o);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const subagents = useQuery(subagentsQuery(t.id)).data ?? [];
  const projectThreads = useQuery(threadsQuery(t.project)).data ?? [];
  const hasLineage = !!t.forked_from || !!t.spawned_by || subagents.length > 0 || projectThreads.some((x) => x.forked_from === t.id);
  const usage = d.usage;
  const ctx = context && context.used !== null ? context : undefined;
  const pct = ctx?.max ? Math.round(((ctx.used ?? 0) / ctx.max) * 100) : null;
  const shortcut = shortcutLabel("thread.details");

  return (
    <Popover open={open} onOpenChange={setOpen}>
      <Tooltip>
        <TooltipTrigger render={<span className="flex shrink-0" />}>
          <PopoverTrigger
            render={<Toggle className="shrink-0" pressed={open} aria-label="Toggle thread details panel" variant="ghost" size="sm" />}
          >
            <SquareMenuIcon className="size-4" />
          </PopoverTrigger>
        </TooltipTrigger>
        <TooltipPopup side="bottom">Toggle thread details{shortcut ? ` (${shortcut})` : ""}</TooltipPopup>
      </Tooltip>
      <PopoverPopup align="end" side="bottom" sideOffset={8} variant="panel" padding="none" aria-label="Thread details">
        <div
          className="dropdown-glass w-80 max-w-[calc(100vw-2rem)] overflow-hidden rounded-2xl"
          data-thread-details-card
          onContextMenu={(e) => {
            if (e.target instanceof Element && e.target.closest("input, textarea, a[href]")) return;
            e.preventDefault();
            setMenu({ x: e.clientX, y: e.clientY });
          }}
        >
          <div className="group/details-items max-h-[min(calc(100dvh-6.5rem),32rem)] overflow-y-auto">
            {visible.changes && (
              <Section title="Changes">
                <Changes entries={entries} machines={machines} />
              </Section>
            )}
            {visible.lineage && hasLineage && (
              <Section title="Lineage">
                <Lineage thread={t} />
              </Section>
            )}
            {visible.sideChats && (
              <Section title="Side chats">
                <SideChats thread={t.id} />
              </Section>
            )}
            {visible.usage && usage && (
              <Section title="Usage">
                <div className="grid grid-cols-[auto_minmax(3rem,1fr)_auto] gap-x-3 text-xs">
                  <UsageRow label="Requests" fill={null} value={usage.requests.toLocaleString()} tooltip="Model calls this thread made" />
                  <UsageRow label="Input" fill={null} value={fmt(usage.input_tokens)} tooltip={`${usage.input_tokens.toLocaleString()} input tokens`} />
                  <UsageRow label="Output" fill={null} value={fmt(usage.output_tokens)} tooltip={`${usage.output_tokens.toLocaleString()} output tokens`} />
                  <UsageRow label="Cached" fill={null} value={fmt(usage.cached_tokens)} tooltip={`${usage.cached_tokens.toLocaleString()} input tokens read from the cache`} />
                </div>
              </Section>
            )}
            {visible.context && ctx && (
              <Section title="Context window">
                <div className="grid grid-cols-[auto_minmax(3rem,1fr)_auto] gap-x-3 text-xs">
                  <UsageRow
                    label="Context"
                    fill={pct}
                    value={ctx.max ? `${fmt(ctx.used ?? 0)} / ${fmt(ctx.max)}` : fmt(ctx.used ?? 0)}
                    tooltip={
                      <>
                        <span className="text-foreground">{pct !== null ? `Context: ${pct}% used` : `Context: ${fmt(ctx.used ?? 0)} tokens used`}</span>
                        {ctx.max && (
                          <span className="text-muted-foreground">
                            {(ctx.used ?? 0).toLocaleString()} of {ctx.max.toLocaleString()} tokens
                          </span>
                        )}
                      </>
                    }
                  />
                </div>
              </Section>
            )}
            {/* Shown only when nothing above shows, so an emptied card can be filled again. */}
            <div className="p-2 group-has-[>section>:last-child:not(:empty)]/details-items:hidden">
              <button
                type="button"
                className={cn(ROW, "h-7 text-xs")}
                onClick={(e) => {
                  const r = e.currentTarget.getBoundingClientRect();
                  setMenu({ x: r.left, y: r.bottom });
                }}
              >
                <SlidersHorizontalIcon className={ICON} aria-hidden />
                <span className="ml-0.5">Choose what to show</span>
              </button>
            </div>
          </div>
        </div>
        <Menu open={menu !== null} onOpenChange={(o) => !o && setMenu(null)}>
          <MenuPopup
            anchor={menu ? { getBoundingClientRect: () => new DOMRect(menu.x, menu.y, 0, 0) } : undefined}
            align="start"
            side="bottom"
          >
            <ThreadDetailsItemsMenuItems />
          </MenuPopup>
        </Menu>
      </PopoverPopup>
    </Popover>
  );
}
