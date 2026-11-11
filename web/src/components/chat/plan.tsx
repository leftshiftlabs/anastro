// Plan mode in the chat (§14.11), after T3 Code's (MIT; see THIRD_PARTY_NOTICES.md):
// the composer's Plan/Build toggle, ProposedPlanCard (collapse, copy, download,
// save to workspace), the "Plan ready" banner, ComposerTasksBadge, and the
// task list the panel's Plan tab shows too.
import { useQuery } from "@tanstack/react-query";
import { BotIcon, CheckIcon, ChevronDownIcon, CircleDotIcon, CircleIcon, EllipsisIcon, ListTodoIcon, PencilRulerIcon } from "lucide-react";
import { useId, useState } from "react";
import { api, call } from "@/api/client";
import { machinesQuery } from "@/api/queries";
import type { components } from "@/api/cluster";
import type { Machine, ThreadDetail } from "@/api/types";
import type { PlanData } from "@/lib/entries";
import {
  collapsible,
  downloadPlan,
  type InteractionMode,
  planBody,
  planFile,
  planFilename,
  planPreview,
  planTitle,
  progress,
  saveCommand,
  type TodoStep,
  workspacePath,
} from "@/lib/plans";
import { SHIFT } from "@/lib/shortcuts";
import { useUi } from "@/lib/store";
import { cn } from "@/lib/utils";
import { notify } from "../notices";
import { Badge } from "../ui/badge";
import { Button } from "../ui/button";
import { Dialog, DialogDescription, DialogFooter, DialogHeader, DialogPanel, DialogPopup, DialogTitle } from "../ui/dialog";
import { Input } from "../ui/input";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "../ui/menu";
import { showCopiedNotice } from "../ui/toast";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";
import { ComposerBanner } from "./composer-banner";
import { Markdown } from "./markdown";

type BashResult = components["schemas"]["BashResult"];

export const MODE_SHORTCUT = `${SHIFT}Tab`;

/** Plan or Build for the next message (T3 Code's interaction mode toggle); Shift+Tab and `/plan`, `/default` in the composer. */
export function InteractionModeToggle({ mode, onMode }: { mode: InteractionMode; onMode(mode: InteractionMode): void }) {
  const plan = mode === "plan";
  const tip = plan ? "Plan mode: click to return to build mode" : "Build mode: click to enter plan mode";
  return (
    <Tooltip>
      <TooltipTrigger
        render={
          <button
            type="button"
            aria-pressed={plan}
            aria-label={tip}
            onClick={() => onMode(plan ? "build" : "plan")}
            className={cn(
              "flex h-7 shrink-0 items-center gap-1.5 rounded-(--control-radius) px-2 text-sm whitespace-nowrap text-muted-foreground hover:bg-accent hover:text-foreground",
              plan && "text-foreground",
            )}
          />
        }
      >
        {plan ? <PencilRulerIcon className="size-3.5" /> : <BotIcon className="size-3.5" />}
        <span className="sr-only sm:not-sr-only">{plan ? "Plan" : "Build"}</span>
      </TooltipTrigger>
      <TooltipPopup side="top">
        {tip} ({MODE_SHORTCUT})
      </TooltipPopup>
    </Tooltip>
  );
}

/** The thread's machine a plan saves to: the one the panel shows if it's the thread's, else the first with a workspace. */
function useSaveTarget(): Machine | undefined {
  const thread = useUi((s) => s.thread);
  const shown = useUi((s) => s.inspector.machine);
  const machines = useQuery({ ...machinesQuery({ thread: thread ?? "" }), enabled: !!thread });
  const live = (machines.data ?? []).filter((m) => m.state !== "destroyed" && !!m.workspace);
  return live.find((m) => m.id === shown) ?? live[0];
}

async function saveToWorkspace(machine: Machine, path: string, contents: string) {
  const r = (await call(
    api.POST("/v1/machines/{id}/bash", { params: { path: { id: machine.id } }, body: { cmd: saveCommand(path, contents), commit: true } }),
  )) as BashResult;
  if (r.exit_code !== 0) throw new Error(r.error || r.output?.trim() || `exit ${r.exit_code ?? "signal"}`);
}

/** Copy, download, and save to the workspace of the thread's machine, under ⋯ (T3 Code's plan actions). */
export function PlanActions({ markdown }: { markdown: string }) {
  const machine = useSaveTarget();
  const [saving, setSaving] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const contents = planFile(markdown);
  const filename = planFilename(markdown);
  const copy = () =>
    void (navigator.clipboard?.writeText(contents) ?? Promise.reject(new Error("The clipboard isn't available.")))
      .then(() => showCopiedNotice("Plan copied"))
      .catch((e: Error) => notify(`Copying the plan: ${e.message}`));
  const save = async (path: string) => {
    const at = workspacePath(path);
    if (!machine) return;
    if (!at) {
      notify("Give a path relative to the workspace, without ..");
      return;
    }
    setBusy(true);
    try {
      await saveToWorkspace(machine, at, contents);
      setSaving(null);
      showCopiedNotice("Plan saved to workspace", `${machine.name}: ${at}`);
    } catch (e) {
      notify(`Saving the plan: ${(e as Error).message}`);
    } finally {
      setBusy(false);
    }
  };
  return (
    <>
      <Menu>
        <MenuTrigger render={<Button aria-label="Plan actions" size="icon-xs" variant="outline" />}>
          <EllipsisIcon className="size-4" />
        </MenuTrigger>
        <MenuPopup align="end">
          <MenuItem onClick={copy}>Copy to clipboard</MenuItem>
          <MenuItem onClick={() => downloadPlan(filename, contents)}>Download as markdown</MenuItem>
          <MenuItem disabled={!machine} onClick={() => setSaving(filename)}>
            Save to workspace
          </MenuItem>
        </MenuPopup>
      </Menu>
      <Dialog open={saving !== null} onOpenChange={(open) => !busy && !open && setSaving(null)}>
        <DialogPopup className="max-w-xl">
          {saving !== null && machine && (
            <SaveForm initial={saving} machine={machine.name} saving={busy} onCancel={() => setSaving(null)} onSave={(p) => void save(p)} />
          )}
        </DialogPopup>
      </Dialog>
    </>
  );
}

function SaveForm({
  initial,
  machine,
  saving,
  onCancel,
  onSave,
}: {
  initial: string;
  machine: string;
  saving: boolean;
  onCancel(): void;
  onSave(path: string): void;
}) {
  const [path, setPath] = useState(initial);
  const id = useId();
  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        onSave(path);
      }}
    >
      <DialogHeader>
        <DialogTitle>Save plan to workspace</DialogTitle>
        <DialogDescription>
          A path relative to <code>/workspace</code> on {machine}. Saving checkpoints the machine.
        </DialogDescription>
      </DialogHeader>
      <DialogPanel>
        <label htmlFor={id} className="grid gap-1.5">
          <span className="text-xs font-medium text-foreground">Workspace path</span>
          <Input id={id} value={path} onChange={(e) => setPath(e.target.value)} spellCheck={false} disabled={saving} autoFocus />
        </label>
      </DialogPanel>
      <DialogFooter>
        <Button type="button" variant="outline" size="sm" onClick={onCancel} disabled={saving}>
          Cancel
        </Button>
        <Button type="submit" size="sm" disabled={saving}>
          {saving ? "Saving..." : "Save"}
        </Button>
      </DialogFooter>
    </form>
  );
}

/** A proposed plan in the log (T3 Code's ProposedPlanCard): long ones collapse to their first lines. */
export function ProposedPlanCard({ plan, findActive = false }: { plan: PlanData; findActive?: boolean }) {
  const [expanded, setExpanded] = useState(false);
  const title = planTitle(plan.markdown) ?? "Proposed plan";
  const body = planBody(plan.markdown);
  const canCollapse = collapsible(plan.markdown);
  const collapsed = canCollapse && !expanded;
  return (
    <div className="rounded-3xl border border-border/80 bg-card/70 p-4 sm:p-5">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="flex min-w-0 items-center gap-2">
          <Badge variant="secondary">Plan</Badge>
          <h3 className="truncate text-sm font-medium text-foreground">{title}</h3>
        </div>
        <PlanActions markdown={plan.markdown} />
      </div>
      <div className="mt-4">
        <div className={cn("relative", collapsed && "max-h-104 overflow-hidden")}>
          <Markdown text={collapsed && !findActive ? planPreview(body) : body} />
          {collapsed && <div className="pointer-events-none absolute inset-x-0 bottom-0 h-24 bg-linear-to-t from-card/95 via-card/80 to-transparent" />}
        </div>
        {canCollapse && (
          <div className="mt-4 flex justify-center">
            <Button size="sm" variant="outline" onClick={() => setExpanded((v) => !v)}>
              {expanded ? "Collapse plan" : "Expand plan"}
            </Button>
          </div>
        )}
      </div>
    </div>
  );
}

const STATUS_LABEL = { pending: "Pending", in_progress: "Running", completed: "Completed" } as const;

/** The steps, each with its status (T3 Code's task list). */
export function TodoList({ steps }: { steps: readonly TodoStep[] }) {
  return (
    <ul aria-label="Tasks" className="grid gap-0.5">
      {steps.map((s, i) => (
        <li key={`${i}-${s.step}`} className="flex items-start gap-2 py-0.5 text-sm">
          <span
            aria-hidden
            className={cn(
              "flex h-5 shrink-0 items-center [&>svg]:size-3.5",
              s.status === "completed" ? "text-success-foreground" : s.status === "in_progress" ? "text-primary" : "text-muted-foreground/40",
            )}
          >
            {s.status === "completed" ? <CheckIcon /> : s.status === "in_progress" ? <CircleDotIcon /> : <CircleIcon />}
          </span>
          <span
            className={cn(
              "min-w-0 wrap-anywhere",
              s.status === "completed" ? "text-muted-foreground/70" : s.status === "in_progress" ? "text-foreground" : "text-muted-foreground",
            )}
          >
            <span className="sr-only">{STATUS_LABEL[s.status]}: </span>
            {s.step}
          </span>
        </li>
      ))}
    </ul>
  );
}

/** The task list on top of the composer: the current step, "3/5", and the list when opened (T3 Code's ComposerTasksBadge). */
export function TasksBanner({ steps }: { steps: readonly TodoStep[] }) {
  const [expanded, setExpanded] = useState(false);
  const p = progress(steps);
  if (p.total === 0) return null;
  return (
    <ComposerBanner.Attachment>
      <ComposerBanner.Root>
        <ComposerBanner.Row
          render={<button type="button" />}
          aria-expanded={expanded}
          aria-label={`${expanded ? "Collapse tasks" : "Tasks"}: ${p.done} of ${p.total} complete. Current task: ${p.current}`}
          onPointerDown={(e) => e.preventDefault()}
          onClick={() => setExpanded((v) => !v)}
        >
          <ComposerBanner.Icon>
            <ListTodoIcon />
          </ComposerBanner.Icon>
          <ComposerBanner.Content>
            <span className="shrink-0 text-muted-foreground">Tasks</span>
            <span className="min-w-0 flex-1 truncate text-left font-medium text-foreground/80">{p.current}</span>
          </ComposerBanner.Content>
          <ComposerBanner.Actions>
            <ComposerBanner.Count className={p.done >= p.total ? "text-success-foreground" : undefined}>
              {p.done}/{p.total}
            </ComposerBanner.Count>
            <ComposerBanner.ToggleIcon expanded={expanded} />
          </ComposerBanner.Actions>
        </ComposerBanner.Row>
        {expanded && (
          <ComposerBanner.Scroll>
            <ComposerBanner.Body className="pb-1">
              <TodoList steps={steps} />
            </ComposerBanner.Body>
          </ComposerBanner.Scroll>
        )}
      </ComposerBanner.Root>
    </ComposerBanner.Attachment>
  );
}

type ThreadPlan = NonNullable<ThreadDetail["plan"]>;
type ThreadTodos = NonNullable<ThreadDetail["todos"]>;

/** The panel's Plan tab: the thread's latest plan, and the task list the agent keeps while it works. */
export function PlanPanel({ plan, todos }: { plan?: ThreadPlan; todos?: ThreadTodos }) {
  const p = todos ? progress(todos.steps) : undefined;
  if (!plan && !todos)
    return (
      <div className="flex min-h-0 flex-1 items-center justify-center px-6 text-center text-xs text-muted-foreground">
        <p>
          No plan yet. Switch the composer to Plan ({MODE_SHORTCUT}, or send <code>/plan</code>) and ask for one: the agent
          investigates, then proposes a plan here before it changes anything.
        </p>
      </div>
    );
  return (
    <div className="min-h-0 flex-1 space-y-6 overflow-y-auto px-4 py-4">
      {todos && p && (
        <section aria-label="Tasks" className="space-y-2">
          <div className="flex items-center gap-2 text-xs">
            <ListTodoIcon className="size-3.5 text-muted-foreground" />
            <span className="font-medium text-foreground">Tasks</span>
            <span className={cn("ml-auto tabular-nums text-muted-foreground", p.done >= p.total && "text-success-foreground")}>
              {p.done} of {p.total} complete
            </span>
          </div>
          {todos.explanation && <p className="text-xs text-muted-foreground">{todos.explanation}</p>}
          <TodoList steps={todos.steps} />
        </section>
      )}
      {plan && (
        <section aria-label="Plan" className="space-y-3">
          <div className="flex items-center gap-2">
            <Badge variant="secondary">Plan</Badge>
            <h3 className="min-w-0 flex-1 truncate text-sm font-medium text-foreground">{planTitle(plan.markdown) ?? "Proposed plan"}</h3>
            <PlanActions markdown={plan.markdown} />
          </div>
          <Markdown text={planBody(plan.markdown)} />
        </section>
      )}
    </div>
  );
}

const pill =
  "flex h-8 items-center justify-center bg-message-action px-4 text-sm font-medium text-message-action-foreground shadow-xs shadow-message-action/24 transition-colors enabled:cursor-pointer hover:bg-message-action-hover disabled:pointer-events-none disabled:opacity-64";

/**
 * The send button while a plan waits (T3 Code's ComposerPrimaryActions): Refine
 * with feedback typed, else Implement, with Implement in a new thread and
 * Refine (back to the composer) beside it.
 */
export function PlanFollowUpActions({
  refine,
  busy,
  onSubmit,
  onImplementInNewThread,
  onRefine,
}: {
  refine: boolean;
  busy: boolean;
  onSubmit(): void;
  onImplementInNewThread(): void;
  onRefine(): void;
}) {
  if (refine)
    return (
      <button type="button" className={cn(pill, "rounded-full")} disabled={busy} onPointerDown={(e) => e.preventDefault()} onClick={onSubmit}>
        {busy ? "Sending..." : "Refine"}
      </button>
    );
  return (
    <div className="flex items-center">
      <button type="button" className={cn(pill, "rounded-l-full")} disabled={busy} onPointerDown={(e) => e.preventDefault()} onClick={onSubmit}>
        {busy ? "Sending..." : "Implement"}
      </button>
      <Menu>
        <MenuTrigger
          render={
            <button
              type="button"
              aria-label="Implementation actions"
              disabled={busy}
              className={cn(pill, "rounded-r-full border-l border-message-action-foreground/20 px-2")}
            />
          }
        >
          <ChevronDownIcon className="size-3.5" />
        </MenuTrigger>
        <MenuPopup align="end" side="top">
          <MenuItem onClick={onImplementInNewThread}>Implement in a new thread</MenuItem>
          <MenuItem onClick={onRefine}>Refine the plan</MenuItem>
        </MenuPopup>
      </Menu>
    </div>
  );
}

/** "Plan ready" and its title, on top of the composer while the plan waits for you (T3 Code's ComposerPlanFollowUpBanner). */
export function PlanReadyBanner({ markdown }: { markdown: string }) {
  const title = planTitle(markdown);
  return (
    <ComposerBanner.Attachment>
      <ComposerBanner.Root>
        <ComposerBanner.Row>
          <ComposerBanner.Icon>
            <PencilRulerIcon />
          </ComposerBanner.Icon>
          <ComposerBanner.Content>
            <span className="shrink-0 font-medium text-muted-foreground">Plan ready</span>
            {title && <span className="min-w-0 flex-1 truncate text-foreground/85">{title}</span>}
          </ComposerBanner.Content>
        </ComposerBanner.Row>
      </ComposerBanner.Root>
    </ComposerBanner.Attachment>
  );
}
