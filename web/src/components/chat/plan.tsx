// Plans and task lists in the chat (§14.11), after T3 Code's (MIT; see
// THIRD_PARTY_NOTICES.md): ProposedPlanCard (collapse, copy, download, save to
// workspace) for the plans older threads' agents proposed, ComposerTasksBadge,
// and the task list.
import { useQuery } from "@tanstack/react-query";
import { CheckIcon, CircleDotIcon, CircleIcon, EllipsisIcon, ListTodoIcon } from "lucide-react";
import { useId, useState } from "react";
import { api, call } from "@/api/client";
import { machinesQuery } from "@/api/queries";
import type { components } from "@/api/cluster";
import type { Machine } from "@/api/types";
import type { PlanData } from "@/lib/entries";
import {
  collapsible,
  downloadPlan,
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
import { useUi } from "@/lib/store";
import { cn } from "@/lib/utils";
import { notify } from "../notices";
import { Badge } from "../ui/badge";
import { Button } from "../ui/button";
import { Dialog, DialogDescription, DialogFooter, DialogHeader, DialogPanel, DialogPopup, DialogTitle } from "../ui/dialog";
import { Input } from "../ui/input";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "../ui/menu";
import { showCopiedNotice } from "../ui/toast";
import { ComposerBanner } from "./composer-banner";
import { Markdown } from "./markdown";

type BashResult = components["schemas"]["BashResult"];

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
