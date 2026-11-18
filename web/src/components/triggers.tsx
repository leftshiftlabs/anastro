// Triggers (docs/board-automation.md §9): a project's schedules, webhooks
// and GitHub events that make a card, message a thread or run a thread, as
// their creator. Settings lists them all; a board lists those putting cards on it.
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { CopyIcon, PlayIcon, PlusIcon, XIcon } from "lucide-react";
import { useState } from "react";
import { api, call, errorMessage } from "@/api/client";
import { boardsQuery, triggersQuery } from "@/api/queries";
import type { Board, GithubEvent, NewTrigger, Trigger, TriggerAction, TriggerOn } from "@/api/types";
import { notify } from "@/components/notices";
import { Choice } from "@/components/page";
import { Button } from "@/components/ui/button";
import { Dialog, DialogDescription, DialogFooter, DialogHeader, DialogPanel, DialogPopup, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Switch } from "@/components/ui/switch";
import { Textarea } from "@/components/ui/textarea";
import { shortAgo } from "@/lib/thread-list";

const events: readonly (readonly [GithubEvent, string])[] = [
  ["pull_request_opened", "A pull request opened"],
  ["check_failed", "A check failed on a pull request"],
  ["review_comment", "A review or review comment"],
  ["push", "A push to a branch"],
];

export function onText(on: TriggerOn): string {
  switch (on.kind) {
    case "schedule":
      return `${on.schedule.startsWith("every ") ? "" : "cron "}${on.schedule}${on.tz ? ` (${on.tz})` : ""}`;
    case "webhook":
      return on.auth === "hmac" ? "Webhook, signed" : "Webhook";
    case "github": {
      const what = events.find(([e]) => e === on.event)?.[1] ?? on.event;
      return `${what}${on.repo ? ` on ${on.repo}` : ""}${on.branch ? ` (${on.branch})` : ""}${on.base ? ` into ${on.base}` : ""}`;
    }
  }
}

export function actionText(a: TriggerAction, boards: Board[]): string {
  switch (a.kind) {
    case "card": {
      const b = boards.find((x) => x.id === a.board || x.name.toLowerCase() === a.board.toLowerCase());
      const column = a.column ? b?.columns.find((c) => c.id === a.column || c.name.toLowerCase() === a.column!.toLowerCase())?.name ?? a.column : undefined;
      return `a card on ${b?.name ?? a.board}${column ? ` in ${column}` : ""}`;
    }
    case "message":
      return a.pull_request_thread ? "a message to the pull request's thread" : "a message to a thread";
    case "run":
      return "a thread off the board";
  }
}

/** Whether a trigger puts cards on the board. */
export function onBoard(t: Trigger, board: Board): boolean {
  return t.action.kind === "card" && (t.action.board === board.id || t.action.board.toLowerCase() === board.name.toLowerCase());
}

/** The project's triggers, or a board's, with switches, runs and a form for a new one. */
export function TriggerList({ project, board, canEdit }: { project: string; board?: Board; canEdit: boolean }) {
  const qc = useQueryClient();
  const list = useQuery(triggersQuery(project));
  const boards = useQuery(boardsQuery(project)).data ?? [];
  const [making, setMaking] = useState(false);
  const [secret, setSecret] = useState<{ name: string; url?: string | null; secret: string }>();
  const shown = (list.data ?? []).filter((t) => !board || onBoard(t, board));
  const refresh = () => void qc.invalidateQueries({ queryKey: ["triggers", project] });
  const at = (t: Trigger) => ({ params: { path: { project, trigger: t.id } } });
  const act = useMutation({
    mutationFn: async ({ t, what }: { t: Trigger; what: "toggle" | "run" | "remove" | "secret" }) => {
      if (what === "toggle") return call(api.PATCH("/v1/projects/{project}/triggers/{trigger}", { ...at(t), body: { enabled: !t.enabled } }));
      if (what === "remove") return call(api.DELETE("/v1/projects/{project}/triggers/{trigger}", at(t)));
      if (what === "secret") {
        const s = await call(api.POST("/v1/projects/{project}/triggers/{trigger}/secret", at(t)));
        setSecret({ name: t.name, url: t.url, secret: s.secret });
        return;
      }
      const r = await call(api.POST("/v1/projects/{project}/triggers/{trigger}/run", { ...at(t), body: {} }));
      notify(r.outcome === "started" ? `${t.name} ran.` : `${t.name}: ${r.outcome}${r.error ? `: ${r.error}` : ""}`);
    },
    onError: (e) => notify(`Failed to change the trigger: ${errorMessage(e)}`),
    onSettled: refresh,
  });
  return (
    <div className="flex flex-col gap-2">
      {list.isPending ? (
        <p className="text-xs text-muted-foreground">Loading…</p>
      ) : shown.length === 0 ? (
        <p className="text-xs text-muted-foreground">{board ? "No triggers put cards on this board." : "No triggers yet."}</p>
      ) : (
        <ul aria-label="Triggers" className="flex flex-col gap-2">
          {shown.map((t) => (
            <TriggerItem key={t.id} project={project} t={t} boards={boards} canEdit={canEdit} onAct={(what) => act.mutate({ t, what })} />
          ))}
        </ul>
      )}
      {canEdit && (
        <Button size="sm" variant="outline" className="self-start" onClick={() => setMaking(true)}>
          <PlusIcon /> New trigger
        </Button>
      )}
      <NewTriggerDialog
        project={project}
        board={board}
        open={making}
        onOpenChange={setMaking}
        onMade={(made) => {
          refresh();
          setMaking(false);
          if (made.secret) setSecret({ name: made.trigger.name, url: made.trigger.url, secret: made.secret });
        }}
      />
      <SecretDialog shown={secret} onClose={() => setSecret(undefined)} />
    </div>
  );
}

function TriggerItem({ project, t, boards, canEdit, onAct }: { project: string; t: Trigger; boards: Board[]; canEdit: boolean; onAct(what: "toggle" | "run" | "remove" | "secret"): void }) {
  const [runs, setRuns] = useState(false);
  const recent = useQuery({
    queryKey: ["triggers", project, t.id, "runs"],
    queryFn: () => call(api.GET("/v1/projects/{project}/triggers/{trigger}/runs", { params: { path: { project, trigger: t.id } } })),
    enabled: runs,
  });
  return (
    <li aria-label={t.name} className="flex flex-col gap-1 rounded-md border px-2.5 py-2 text-sm">
      <div className="flex items-center gap-2">
        <span className="min-w-0 flex-1 truncate font-medium">{t.name}</span>
        <Switch size="sm" aria-label={`${t.name} on`} checked={t.enabled} disabled={!canEdit} onCheckedChange={() => onAct("toggle")} />
        {canEdit && (
          <Button size="xs" variant="ghost" aria-label={`Run ${t.name} now`} onClick={() => onAct("run")}>
            <PlayIcon />
          </Button>
        )}
        <Button size="xs" variant="ghost" onClick={() => setRuns(!runs)}>
          Runs
        </Button>
        {canEdit && (
          <Button size="xs" variant="ghost" aria-label={`Remove ${t.name}`} onClick={() => onAct("remove")}>
            <XIcon />
          </Button>
        )}
      </div>
      <p className="text-xs text-muted-foreground">
        {onText(t.on)} → {actionText(t.action, boards)}
        {t.created_by ? `, as ${t.created_by}` : ""}
        {t.next_at ? ` · next ${new Date(t.next_at).toLocaleString()}` : ""}
        {t.max_running > 1 ? ` · ${t.max_running} at once` : ""}
      </p>
      {t.url && (
        <div className="flex items-center gap-1.5">
          <code className="min-w-0 flex-1 truncate rounded bg-muted px-1.5 py-0.5 text-xs">POST {t.url}</code>
          <Button size="xs" variant="ghost" aria-label="Copy the webhook URL" onClick={() => void navigator.clipboard?.writeText(t.url!)}>
            <CopyIcon />
          </Button>
          {canEdit && (
            <Button size="xs" variant="ghost" onClick={() => onAct("secret")}>
              New secret
            </Button>
          )}
        </div>
      )}
      {runs && (
        <ul aria-label={`${t.name} runs`} className="flex flex-col gap-0.5 text-xs">
          {(recent.data ?? []).length === 0 && <li className="text-muted-foreground">{recent.isPending ? "Loading…" : "No runs yet."}</li>}
          {(recent.data ?? []).slice(0, 10).map((r) => (
            <li key={r.id} className="flex gap-2">
              <span className="w-12 shrink-0 text-muted-foreground">{shortAgo(r.at, Date.now())}</span>
              <span className="w-16 shrink-0">{r.fired_by}</span>
              <span className={r.outcome === "failed" ? "text-destructive-foreground" : r.outcome === "started" ? "" : "text-muted-foreground"}>{r.outcome}</span>
              {r.error && <span className="min-w-0 truncate text-muted-foreground">{r.error}</span>}
            </li>
          ))}
        </ul>
      )}
    </li>
  );
}

function SecretDialog({ shown, onClose }: { shown?: { name: string; url?: string | null; secret: string }; onClose(): void }) {
  return (
    <Dialog open={!!shown} onOpenChange={(o) => !o && onClose()}>
      <DialogPopup className="max-w-lg">
        <DialogHeader>
          <DialogTitle>{shown?.name}'s secret</DialogTitle>
          <DialogDescription>Copy it now: it's shown this once. Senders put it in the X-Anastro-Secret header, or sign the body with it.</DialogDescription>
        </DialogHeader>
        <DialogPanel className="flex flex-col gap-2">
          {shown?.url && <code className="break-all rounded bg-muted px-2 py-1 text-xs">POST {shown.url}</code>}
          <div className="flex items-center gap-1.5">
            <code aria-label="Secret" className="min-w-0 flex-1 break-all rounded bg-muted px-2 py-1 text-xs">
              {shown?.secret}
            </code>
            <Button size="xs" variant="ghost" aria-label="Copy the secret" onClick={() => void navigator.clipboard?.writeText(shown?.secret ?? "")}>
              <CopyIcon />
            </Button>
          </div>
        </DialogPanel>
        <DialogFooter>
          <Button onClick={onClose}>Done</Button>
        </DialogFooter>
      </DialogPopup>
    </Dialog>
  );
}

type OnKind = TriggerOn["kind"];
type ActionKind = TriggerAction["kind"];

function NewTriggerDialog({
  project,
  board,
  open,
  onOpenChange,
  onMade,
}: {
  project: string;
  board?: Board;
  open: boolean;
  onOpenChange(o: boolean): void;
  onMade(made: { trigger: Trigger; secret?: string | null }): void;
}) {
  const boards = useQuery({ ...boardsQuery(project), enabled: open }).data ?? [];
  const repos =
    useQuery({
      queryKey: ["projects", project, "repos"],
      queryFn: () => call(api.GET("/v1/projects/{project}/repos", { params: { path: { project } } })),
      enabled: open,
    }).data ?? [];
  const [name, setName] = useState("");
  const [onKind, setOnKind] = useState<OnKind>("schedule");
  const [schedule, setSchedule] = useState("0 9 * * 1-5");
  const [tz, setTz] = useState(() => Intl.DateTimeFormat().resolvedOptions().timeZone ?? "UTC");
  const [hmac, setHmac] = useState("secret");
  const [event, setEvent] = useState<GithubEvent>("pull_request_opened");
  const [repo, setRepo] = useState("all");
  const [base, setBase] = useState("");
  const [labels, setLabels] = useState("");
  const [branch, setBranch] = useState("");
  const [actionKind, setActionKind] = useState<ActionKind>("card");
  const [boardId, setBoardId] = useState("");
  const [column, setColumn] = useState("first");
  const [title, setTitle] = useState("");
  const [description, setDescription] = useState("");
  const [toPr, setToPr] = useState("pr");
  const [thread, setThread] = useState("");
  const [prompt, setPrompt] = useState("");
  const [access, setAccess] = useState("supervised");
  const [most, setMost] = useState("1");
  const chosenBoard = board ?? boards.find((b) => b.id === boardId) ?? boards[0];
  const pullEvent = onKind === "github" && event !== "push";
  const body = (): NewTrigger => {
    const on: TriggerOn =
      onKind === "schedule"
        ? { kind: "schedule", schedule: schedule.trim(), ...(tz.trim() && tz !== "UTC" ? { tz: tz.trim() } : {}) }
        : onKind === "webhook"
          ? { kind: "webhook", auth: hmac === "hmac" ? "hmac" : "secret" }
          : {
              kind: "github",
              event,
              ...(repo !== "all" ? { repo } : {}),
              ...(base.trim() ? { base: base.trim() } : {}),
              labels: labels.split(",").map((l) => l.trim()).filter(Boolean),
              ...(event === "push" && branch.trim() ? { branch: branch.trim() } : {}),
            };
    const action: TriggerAction =
      actionKind === "card"
        ? { kind: "card", board: chosenBoard?.id ?? "", ...(column !== "first" ? { column } : {}), title, description }
        : actionKind === "message"
          ? pullEvent && toPr === "pr"
            ? { kind: "message", pull_request_thread: true, prompt }
            : { kind: "message", thread: thread.trim(), prompt }
          : { kind: "run", title, prompt, access: access === "full" ? "full" : "supervised" };
    return { name: name.trim(), on, action, max_running: Number.parseInt(most, 10) || 1 };
  };
  const make = useMutation({
    mutationFn: () => call(api.POST("/v1/projects/{project}/triggers", { params: { path: { project } }, body: body() })),
    onSuccess: (made) => {
      setName("");
      setTitle("");
      setPrompt("");
      setDescription("");
      onMade(made);
    },
  });
  const columns = chosenBoard?.columns ?? [];
  const help = "Templates: {{trigger.name}}, {{run.at}}, {{webhook.body.path}}, {{github.pr.title}}, {{github.pr.url}}, {{github.review.body}}, {{github.check.name}}, {{github.push.branch}}";
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogPopup className="max-w-lg">
        <DialogHeader>
          <DialogTitle>New trigger</DialogTitle>
          <DialogDescription>
            It acts as you. Threads it starts are supervised unless you say otherwise, and what comes from outside reaches agents marked as data.
          </DialogDescription>
        </DialogHeader>
        <form
          onSubmit={(e) => {
            e.preventDefault();
            make.mutate();
          }}
        >
          <DialogPanel className="flex flex-col gap-2.5">
            <Input aria-label="Name" placeholder="Name" value={name} onChange={(e) => setName(e.target.value)} required />
            <div className="flex flex-col gap-1.5">
              <span className="text-xs font-medium text-muted-foreground">When</span>
              <Choice<OnKind>
                label="Fires on"
                value={onKind}
                options={[
                  ["schedule", "On a schedule"],
                  ["webhook", "A webhook"],
                  ["github", "A GitHub event"],
                ]}
                onChange={setOnKind}
                className="w-full"
              />
              {onKind === "schedule" && (
                <div className="flex gap-2">
                  <Input aria-label="Schedule" placeholder="0 9 * * 1-5, or every 15m" value={schedule} onChange={(e) => setSchedule(e.target.value)} />
                  <Input aria-label="Time zone" className="w-44" value={tz} onChange={(e) => setTz(e.target.value)} />
                </div>
              )}
              {onKind === "webhook" && (
                <Choice
                  label="Authenticated by"
                  value={hmac}
                  options={[
                    ["secret", "The secret, in a header"],
                    ["hmac", "A signature of the body (HMAC)"],
                  ]}
                  onChange={setHmac}
                  className="w-full"
                />
              )}
              {onKind === "github" && (
                <>
                  <Choice<GithubEvent> label="Event" value={event} options={events} onChange={setEvent} className="w-full" />
                  <div className="flex gap-2">
                    <Choice label="Repository" value={repo} options={[["all", "All the project's repositories"], ...repos.map((r): [string, string] => [r.repo, r.repo])]} onChange={setRepo} />
                    {event === "push" ? (
                      <Input aria-label="Branch" placeholder="Branch, * for any characters" value={branch} onChange={(e) => setBranch(e.target.value)} />
                    ) : (
                      <Input aria-label="Base branch" placeholder="Into branch (any)" value={base} onChange={(e) => setBase(e.target.value)} />
                    )}
                  </div>
                  {event !== "push" && <Input aria-label="Labels" placeholder="With all these labels (comma-separated)" value={labels} onChange={(e) => setLabels(e.target.value)} />}
                </>
              )}
            </div>
            <div className="flex flex-col gap-1.5">
              <span className="text-xs font-medium text-muted-foreground">Do</span>
              <Choice<ActionKind>
                label="Action"
                value={actionKind}
                options={[
                  ["card", "Make a card"],
                  ["message", "Message a thread"],
                  ["run", "Run a thread off the board"],
                ]}
                onChange={setActionKind}
                className="w-full"
              />
              {actionKind === "card" && (
                <div className="flex gap-2">
                  {!board && <Choice label="Board" value={chosenBoard?.id ?? ""} options={boards.map((b): [string, string] => [b.id, b.name])} onChange={setBoardId} />}
                  <Choice
                    label="Column"
                    value={column}
                    options={[["first", columns[0]?.name ?? "First column"], ...columns.slice(1).map((c): [string, string] => [c.id, c.name])]}
                    onChange={setColumn}
                  />
                </div>
              )}
              {actionKind === "message" &&
                (pullEvent ? (
                  <Choice
                    label="To"
                    value={toPr}
                    options={[
                      ["pr", "The pull request's thread"],
                      ["thread", "A thread"],
                    ]}
                    onChange={setToPr}
                    className="w-full"
                  />
                ) : null)}
              {actionKind === "message" && !(pullEvent && toPr === "pr") && (
                <Input aria-label="Thread ID" placeholder="Thread ID" value={thread} onChange={(e) => setThread(e.target.value)} />
              )}
              {actionKind !== "message" && <Input aria-label="Title" placeholder="Title" value={title} onChange={(e) => setTitle(e.target.value)} />}
              {actionKind === "card" ? (
                <Textarea aria-label="Description" placeholder="Description" value={description} onChange={(e) => setDescription(e.target.value)} />
              ) : (
                <Textarea aria-label="Prompt" placeholder="Prompt" value={prompt} onChange={(e) => setPrompt(e.target.value)} />
              )}
              {actionKind === "run" && (
                <Choice
                  label="Access"
                  value={access}
                  options={[
                    ["supervised", "Supervised"],
                    ["full", "Full access"],
                  ]}
                  onChange={setAccess}
                />
              )}
              <p className="text-xs text-muted-foreground">{help}</p>
            </div>
            <label className="flex items-center gap-2 text-sm">
              At most
              <Input aria-label="At most at once" type="number" min={1} max={20} className="w-16" value={most} onChange={(e) => setMost(e.target.value)} />
              running at once; firings past it are skipped
            </label>
            {make.isError && <p className="text-xs text-destructive-foreground">{errorMessage(make.error)}</p>}
          </DialogPanel>
          <DialogFooter>
            <Button type="submit" disabled={make.isPending || !name.trim()}>
              Make trigger
            </Button>
          </DialogFooter>
        </form>
      </DialogPopup>
    </Dialog>
  );
}
