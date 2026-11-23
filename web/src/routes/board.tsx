// A project's board (docs/boards.md §6): its columns side by side, cards
// dragged between them (or moved with Move to), drafts started, and each
// column's step. On a phone one column fills the width and they snap.
import {
  type CollisionDetection,
  closestCorners,
  DndContext,
  type DragEndEvent,
  DragOverlay,
  type DragStartEvent,
  KeyboardSensor,
  MouseSensor,
  pointerWithin,
  TouchSensor,
  useDroppable,
  useSensor,
  useSensors,
} from "@dnd-kit/core";
import { SortableContext, sortableKeyboardCoordinates, useSortable, verticalListSortingStrategy } from "@dnd-kit/sortable";
import { CSS } from "@dnd-kit/utilities";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate } from "@tanstack/react-router";
import {
  ArrowLeftIcon,
  ArrowRightIcon,
  CheckIcon,
  ChevronLeftIcon,
  ChevronRightIcon,
  CircleDotIcon,
  EllipsisIcon,
  ExternalLinkIcon,
  GitMergeIcon,
  GitPullRequestIcon,
  LinkIcon,
  MessageSquareWarningIcon,
  MoveRightIcon,
  PencilIcon,
  PlayIcon,
  PlusIcon,
  ShieldCheckIcon,
  ShieldOffIcon,
  SparklesIcon,
  Trash2Icon,
  XIcon,
  ZapIcon,
} from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { api, call, errorMessage } from "@/api/client";
import { boardQuery, boardsQuery, projectMembersQuery, projectsQuery } from "@/api/queries";
import { WorkflowEventsEditor, emptyEvents, type WorkflowEvents } from "@/components/workflow-events";
import type { BoardColumn, BoardDetail, Card, ColumnGate, IssueHit, LinearTeam, Source, Step } from "@/api/types";
import { ChangesDialog } from "@/components/card-gate";
import { TriggerList } from "@/components/triggers";
import { ConfirmDialog } from "@/components/confirm";
import { notify } from "@/components/notices";
import { Choice, PageHeader } from "@/components/page";
import { Button } from "@/components/ui/button";
import { Dialog, DialogDescription, DialogFooter, DialogHeader, DialogPanel, DialogPopup, DialogTitle } from "@/components/ui/dialog";
import { Empty, EmptyDescription, EmptyHeader, EmptyTitle } from "@/components/ui/empty";
import { Input } from "@/components/ui/input";
import { Menu, MenuItem, MenuPopup, MenuSeparator, MenuSub, MenuSubPopup, MenuSubTrigger, MenuTrigger } from "@/components/ui/menu";
import { Rows } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";
import { Textarea } from "@/components/ui/textarea";
import { cardStatus, dropPlace, lanes, moveCard, reviewLabel, startsOnEntry, stepLabel } from "@/lib/board";
import { useCompact } from "@/lib/compact";
import { useLiveUp } from "@/lib/live";
import { shortAgo } from "@/lib/thread-list";
import { cn } from "@/lib/utils";

// What's under the pointer first: closest corners alone often picks the
// dragged card's own slot over the tall column it's dropped on.
const collision: CollisionDetection = (args) => {
  const under = pointerWithin(args);
  return under.length ? under : closestCorners(args);
};

type Path = { project: string; board: string };

const path = (p: Path) => ({ params: { path: p } });

export function BoardView({ projectId, boardId }: { projectId: string; boardId: string }) {
  const p = { project: projectId, board: boardId };
  const project = useQuery(projectsQuery).data?.find((x) => x.id === projectId);
  const off = project !== undefined && !project.boards;
  const query = useQuery({ ...boardQuery(projectId, boardId), enabled: !!project?.boards });
  const qc = useQueryClient();
  const navigate = useNavigate();
  const compact = useCompact();
  const live = useLiveUp();
  const [renaming, setRenaming] = useState<string | null>(null);
  const [deleting, setDeleting] = useState(false);
  const [editing, setEditing] = useState<Card | "new" | null>(null);
  const [stepping, setStepping] = useState<BoardColumn | null>(null);
  const [gating, setGating] = useState<BoardColumn | null>(null);
  const [ruling, setRuling] = useState<BoardColumn | null>(null);
  const [linearing, setLinearing] = useState<BoardColumn | null>(null);
  const linearTeams = useQuery(linearTeamsQuery(projectId)).data ?? [];
  const [depending, setDepending] = useState<Card | null>(null);
  const [sourcing, setSourcing] = useState(false);
  const [triggering, setTriggering] = useState(false);
  const [asking, setAsking] = useState<Card | null>(null);
  const [adding, setAdding] = useState(false);
  const [dragging, setDragging] = useState<string | null>(null);
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const t = setInterval(() => setNow(Date.now()), 60_000);
    return () => clearInterval(t);
  }, []);
  const key = boardQuery(projectId, boardId).queryKey;
  const refresh = () => {
    void qc.invalidateQueries({ queryKey: key });
    void qc.invalidateQueries({ queryKey: boardsQuery(projectId).queryKey });
  };

  const rename = useMutation({
    mutationFn: (name: string) => call(api.PATCH("/v1/projects/{project}/boards/{board}", { ...path(p), body: { name } })),
    onSuccess: (d) => qc.setQueryData(key, d),
    onError: (e) => notify(`Failed to rename the board: ${errorMessage(e)}`),
    onSettled: refresh,
  });
  const remove = useMutation({
    mutationFn: () => call(api.DELETE("/v1/projects/{project}/boards/{board}", path(p))),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: boardsQuery(projectId).queryKey });
      void navigate({ to: "/projects/$projectId", params: { projectId } });
    },
    onError: (e) => notify(`Failed to delete the board: ${errorMessage(e)}`),
  });
  const move = useMutation({
    mutationFn: ({ card, column, position, force }: { card: string; column: string; position: number; force?: boolean }) =>
      call(
        api.PATCH("/v1/projects/{project}/boards/{board}/cards/{card}", {
          params: { path: { ...p, card } },
          body: force ? { column, position, force } : { column, position },
        }),
      ),
    onMutate: async ({ card, column, position }) => {
      await qc.cancelQueries({ queryKey: key });
      const before = qc.getQueryData<BoardDetail>(key);
      if (before) qc.setQueryData(key, moveCard(before, card, column, position));
      return { before };
    },
    onSuccess: (r) => {
      if (r.step_error) notify(`Moved, but the column's step wasn't sent: ${r.step_error}`);
    },
    onError: (e, _, ctx) => {
      if (ctx?.before) qc.setQueryData(key, ctx.before);
      notify(`Failed to move the card: ${errorMessage(e)}`);
    },
    onSettled: refresh,
  });
  const cardAction = useMutation({
    mutationFn: ({ card, action }: { card: string; action: "start" | "remove" }) =>
      action === "start"
        ? call(api.POST("/v1/projects/{project}/boards/{board}/cards/{card}/start", { params: { path: { ...p, card } } }))
        : call(api.DELETE("/v1/projects/{project}/boards/{board}/cards/{card}", { params: { path: { ...p, card } } })),
    onError: (e, { action }) => notify(`Failed to ${action === "start" ? "start" : "remove"} the card: ${errorMessage(e)}`),
    onSettled: refresh,
  });
  const issueState = useMutation({
    mutationFn: ({ card, to }: { card: string; to: { open: boolean } | { state: string } }) =>
      call(api.POST("/v1/projects/{project}/boards/{board}/cards/{card}/issue", { params: { path: { ...p, card } }, body: to })),
    onError: (e) => notify(`Failed to change the issue: ${errorMessage(e)}`),
    onSettled: refresh,
  });
  const review = useMutation({
    mutationFn: ({ card, decision, comment }: { card: string; decision: "approve" | "request_changes"; comment?: string }) =>
      call(api.POST("/v1/projects/{project}/boards/{board}/cards/{card}/review", { params: { path: { ...p, card } }, body: { decision, comment: comment ?? "" } })),
    onSuccess: (r) => {
      setAsking(null);
      if (r.step_error) notify(`Recorded, but the message to its thread wasn't sent: ${r.step_error}`);
    },
    onError: (e) => notify(`Failed to review the card: ${errorMessage(e)}`),
    onSettled: refresh,
  });
  const columnAction = useMutation({
    mutationFn: ({ column, body }: { column: string; body: { name?: string; position?: number; step?: Step | null } | "delete" }) =>
      body === "delete"
        ? call(api.DELETE("/v1/projects/{project}/boards/{board}/columns/{column}", { params: { path: { ...p, column } } }))
        : call(api.PATCH("/v1/projects/{project}/boards/{board}/columns/{column}", { params: { path: { ...p, column } }, body })),
    onError: (e) => notify(`Failed to change the column: ${errorMessage(e)}`),
    onSettled: refresh,
  });

  const sensors = useSensors(
    useSensor(MouseSensor, { activationConstraint: { distance: 6 } }),
    // A long press, so a swipe still scrolls between columns.
    useSensor(TouchSensor, { activationConstraint: { delay: 250, tolerance: 8 } }),
    useSensor(KeyboardSensor, { coordinateGetter: sortableKeyboardCoordinates }),
  );

  const d = query.data;
  if (off) {
    return (
      <>
        <PageHeader title="Board" />
        <Empty>
          <EmptyHeader>
            <EmptyTitle>Boards are off</EmptyTitle>
            <EmptyDescription>
              {project.display_name}'s owners turn boards on in its{" "}
              <Link to="/projects/$projectId/settings" params={{ projectId }}>
                settings
              </Link>
              .
            </EmptyDescription>
          </EmptyHeader>
        </Empty>
      </>
    );
  }
  if (query.isPending) {
    return (
      <>
        <PageHeader title="Board" />
        <div className="p-5">
          <Rows n={4} />
        </div>
      </>
    );
  }
  if (query.isError || !d) {
    return (
      <>
        <PageHeader title="Board" />
        <Empty>
          <EmptyHeader>
            <EmptyTitle>No such board</EmptyTitle>
            <EmptyDescription>{query.error ? errorMessage(query.error) : "It may have been deleted."}</EmptyDescription>
          </EmptyHeader>
        </Empty>
      </>
    );
  }
  const columns = lanes(d);
  const moveTo = (card: Card, column: string, position?: number, force?: boolean) => {
    const at = position ?? d.cards.filter((c) => c.column === column && c.id !== card.id).length;
    if (card.column === column && position === undefined) return;
    move.mutate({ card: card.id, column, position: at, force });
  };
  const onDragStart = (e: DragStartEvent) => setDragging(String(e.active.id));
  const onDragEnd = (e: DragEndEvent) => {
    setDragging(null);
    if (!e.over) return;
    const place = dropPlace(d, String(e.active.id), String(e.over.id));
    const card = d.cards.find((c) => c.id === e.active.id);
    if (!place || !card) return;
    if (place.column === card.column && place.position === card.position) return;
    move.mutate({ card: card.id, ...place });
  };
  const dragged = dragging ? d.cards.find((c) => c.id === dragging) : undefined;
  const commitRename = () => {
    const name = renaming?.trim() ?? "";
    setRenaming(null);
    if (name && name !== d.board.name) rename.mutate(name);
  };

  return (
    <>
      <PageHeader
        title={
          renaming !== null ? (
            <input
              autoFocus
              aria-label="Board name"
              value={renaming}
              onChange={(e) => setRenaming(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") commitRename();
                if (e.key === "Escape") setRenaming(null);
              }}
              onBlur={commitRename}
              className="rounded-sm bg-background px-1 text-sm outline-none ring-1 ring-ring"
            />
          ) : (
            <span onDoubleClick={() => setRenaming(d.board.name)}>{d.board.name}</span>
          )
        }
        titleLabel={d.board.name}
        context={
          project &&
          !compact && (
            <Link to="/projects/$projectId" params={{ projectId }} className="hover:text-foreground">
              {project.display_name}
            </Link>
          )
        }
      >
        {!live && (
          <span
            role="status"
            title="Not live: the board refreshes every few seconds until the connection is back"
            className="size-2 shrink-0 rounded-full bg-warning"
            aria-label="Not live"
          />
        )}
        {compact ? (
          <Button size="icon-sm" aria-label="Add card" onClick={() => setEditing("new")}>
            <PlusIcon />
          </Button>
        ) : (
          <Button size="sm" onClick={() => setEditing("new")}>
            <PlusIcon /> Add card
          </Button>
        )}
        <Menu>
          <MenuTrigger render={<Button size="icon-sm" variant="ghost" aria-label="Board actions" />}>
            <EllipsisIcon />
          </MenuTrigger>
          <MenuPopup align="end">
            <MenuItem onClick={() => setRenaming(d.board.name)}>
              <PencilIcon /> Rename board
            </MenuItem>
            <MenuItem onClick={() => setAdding(true)}>
              <PlusIcon /> Add column
            </MenuItem>
            <MenuItem onClick={() => setSourcing(true)}>
              <CircleDotIcon /> Sources
            </MenuItem>
            <MenuItem onClick={() => setTriggering(true)}>
              <ZapIcon /> Triggers
            </MenuItem>
            <MenuSeparator />
            <MenuItem variant="destructive" onClick={() => setDeleting(true)}>
              <Trash2Icon /> Delete board
            </MenuItem>
          </MenuPopup>
        </Menu>
      </PageHeader>
      {compact && <ColumnTabs columns={columns.map((l) => l.column)} />}
      <DndContext sensors={sensors} collisionDetection={collision} onDragStart={onDragStart} onDragEnd={onDragEnd} onDragCancel={() => setDragging(null)}>
        <ColumnStrip compact={compact}>
          {columns.map(({ column, cards }, i) => (
            <Lane
              key={column.id}
              column={column}
              cards={cards}
              compact={compact}
              first={i === 0}
              last={i === columns.length - 1}
              now={now}
              projectId={projectId}
              columns={columns.map((l) => l.column)}
              onEdit={(c) => setEditing(c)}
              onMove={moveTo}
              onCardAction={(card, action) => cardAction.mutate({ card: card.id, action })}
              onColumn={(body) => columnAction.mutate({ column: column.id, body })}
              onStep={() => setStepping(column)}
              onGate={() => setGating(column)}
              onRules={() => setRuling(column)}
              onDepend={(card) => setDepending(card)}
              onIssue={(card, to) => issueState.mutate({ card: card.id, to })}
              onLinear={linearTeams.length > 0 ? () => setLinearing(column) : undefined}
              onReview={(card, decision) => (decision === "approve" ? review.mutate({ card: card.id, decision }) : setAsking(card))}
            />
          ))}
          {!compact && (
            <div className="w-64 shrink-0">
              <Button variant="ghost" className="w-full justify-start text-muted-foreground" onClick={() => setAdding(true)}>
                <PlusIcon /> Add column
              </Button>
            </div>
          )}
        </ColumnStrip>
        <DragOverlay>{dragged ? <CardBody card={dragged} column={columns.find((l) => l.column.id === dragged.column)?.column} now={now} lifted /> : null}</DragOverlay>
      </DndContext>
      <CardDialog
        key={editing === null ? "closed" : editing === "new" ? "new" : editing.id}
        p={p}
        card={editing}
        columns={columns.map((l) => l.column)}
        onClose={() => setEditing(null)}
        onDone={refresh}
      />
      <StepDialog key={stepping?.id ?? "none"} p={p} column={stepping} columns={d.board.columns} onClose={() => setStepping(null)} onDone={refresh} />
      <GateDialog key={gating?.id ?? "no-gate"} p={p} column={gating} onClose={() => setGating(null)} onDone={refresh} />
      <LinearStatesDialog key={linearing?.id ?? "no-linear"} p={p} column={linearing} teams={linearTeams} onClose={() => setLinearing(null)} onDone={refresh} />
      <RulesDialog key={ruling?.id ?? "no-rules"} p={p} column={ruling} columns={columns.map((l) => l.column)} onClose={() => setRuling(null)} onDone={refresh} />
      <DependenciesDialog
        key={depending?.id ?? "no-deps"}
        p={p}
        card={depending ? (d.cards.find((c) => c.id === depending.id) ?? depending) : null}
        cards={d.cards}
        onClose={() => setDepending(null)}
        onDone={refresh}
      />
      <ChangesDialog
        key={asking?.id ?? "no-ask"}
        card={asking}
        pending={review.isPending}
        onClose={() => setAsking(null)}
        onSend={(comment) => asking && review.mutate({ card: asking.id, decision: "request_changes", comment })}
      />
      <AddColumnDialog p={p} open={adding} onOpenChange={setAdding} onDone={refresh} />
      <SourcesDialog p={p} open={sourcing} columns={columns.map((l) => l.column)} onOpenChange={setSourcing} onDone={refresh} />
      <Dialog open={triggering} onOpenChange={setTriggering}>
        <DialogPopup className="max-w-lg">
          <DialogHeader>
            <DialogTitle>Triggers</DialogTitle>
            <DialogDescription>Schedules, webhooks and GitHub events that put cards on this board. Settings lists all the project's.</DialogDescription>
          </DialogHeader>
          <DialogPanel>
            <TriggerList project={p.project} board={d.board} canEdit />
          </DialogPanel>
        </DialogPopup>
      </Dialog>
      <ConfirmDialog
        open={deleting}
        onOpenChange={setDeleting}
        title={`Delete board "${d.board.name}"?`}
        description="Its cards go with it. Their threads stay as they are."
        action="Delete"
        onConfirm={() => remove.mutate()}
      />
    </>
  );
}

/** The row of columns. On a wide screen, an edge with columns past it fades and gets a button that scrolls one column over. */
function ColumnStrip({ compact, children }: { compact: boolean; children: ReactNode }) {
  const ref = useRef<HTMLDivElement>(null);
  const [edges, setEdges] = useState({ start: false, end: false });
  const update = () => {
    const el = ref.current;
    if (!el || compact) return;
    const start = el.scrollLeft > 1;
    const end = el.scrollLeft + el.clientWidth < el.scrollWidth - 1;
    setEdges((e) => (e.start === start && e.end === end ? e : { start, end }));
  };
  useEffect(update);
  useEffect(() => {
    const el = ref.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(update);
    ro.observe(el);
    return () => ro.disconnect();
  }, [compact]);
  const by = (dir: 1 | -1) => ref.current?.scrollBy({ left: dir * 300, behavior: "smooth" });
  const fade = !compact && (edges.start || edges.end)
    ? `linear-gradient(to right, ${edges.start ? "transparent, black 3rem" : "black"}, ${edges.end ? "black calc(100% - 3rem), transparent" : "black"})`
    : undefined;
  return (
    <div className="relative flex min-h-0 flex-1">
      <div
        ref={ref}
        role="list"
        aria-label="Columns"
        onScroll={update}
        style={{ maskImage: fade, WebkitMaskImage: fade }}
        className={cn("flex min-h-0 min-w-0 flex-1 overflow-x-auto", compact ? "snap-x snap-mandatory gap-0" : "gap-3 p-4")}
      >
        {children}
      </div>
      {!compact && edges.start && (
        <Button size="icon-sm" variant="outline" aria-label="Scroll to earlier columns" className="absolute top-1/2 left-2 -translate-y-1/2 rounded-full shadow-sm" onClick={() => by(-1)}>
          <ChevronLeftIcon />
        </Button>
      )}
      {!compact && edges.end && (
        <Button size="icon-sm" variant="outline" aria-label="Scroll to later columns" className="absolute top-1/2 right-2 -translate-y-1/2 rounded-full shadow-sm" onClick={() => by(1)}>
          <ChevronRightIcon />
        </Button>
      )}
    </div>
  );
}

/** A phone's row of column names, each scrolling its column into view. */
function ColumnTabs({ columns }: { columns: BoardColumn[] }) {
  return (
    <nav aria-label="Jump to column" className="flex shrink-0 gap-1 overflow-x-auto border-b px-3 py-1.5">
      {columns.map((c) => (
        <button
          key={c.id}
          type="button"
          onClick={() => document.getElementById(`column-${c.id}`)?.scrollIntoView({ behavior: "smooth", inline: "start", block: "nearest" })}
          className="shrink-0 rounded-md px-2 py-1 text-xs text-muted-foreground hover:bg-accent hover:text-foreground"
        >
          {c.name} <span className="tabular-nums">{c.cards}</span>
        </button>
      ))}
    </nav>
  );
}

function Lane(props: {
  column: BoardColumn;
  cards: Card[];
  compact: boolean;
  first: boolean;
  last: boolean;
  now: number;
  projectId: string;
  columns: BoardColumn[];
  onEdit(c: Card): void;
  onMove(c: Card, column: string, position?: number, force?: boolean): void;
  onCardAction(c: Card, action: "start" | "remove"): void;
  onColumn(body: { name?: string; position?: number } | "delete"): void;
  onStep(): void;
  onGate(): void;
  onRules(): void;
  onDepend(c: Card): void;
  onIssue(c: Card, to: { open: boolean } | { state: string }): void;
  onLinear?(): void;
  onReview(c: Card, decision: "approve" | "request_changes"): void;
}) {
  const { column, cards, compact } = props;
  const drop = useDroppable({ id: column.id });
  const [renaming, setRenaming] = useState<string | null>(null);
  const commit = () => {
    const name = renaming?.trim() ?? "";
    setRenaming(null);
    if (name && name !== column.name) props.onColumn({ name });
  };
  return (
    <section
      id={`column-${column.id}`}
      role="listitem"
      aria-label={column.name}
      className={cn(
        "flex min-h-0 shrink-0 flex-col",
        compact ? "w-full snap-start px-3 pt-3" : "w-72 rounded-xl bg-muted/40 p-2",
        drop.isOver && !compact && "ring-2 ring-ring/40",
      )}
    >
      <header className="flex h-8 items-center gap-2 px-1.5">
        {renaming !== null ? (
          <input
            autoFocus
            aria-label="Column name"
            value={renaming}
            onChange={(e) => setRenaming(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") commit();
              if (e.key === "Escape") setRenaming(null);
            }}
            onBlur={commit}
            className="min-w-0 flex-1 rounded-sm bg-background px-1 text-sm outline-none ring-1 ring-ring"
          />
        ) : (
          <h2 className="min-w-0 truncate text-sm font-medium" onDoubleClick={() => setRenaming(column.name)}>
            {column.name}
          </h2>
        )}
        <span className="text-xs tabular-nums text-muted-foreground">{column.cards}</span>
        {(column.step || column.events) && (
          <button
            type="button"
            onClick={props.onStep}
            title={column.step?.prompt ?? "Workflow events"}
            className="flex items-center gap-1 rounded-md px-1 text-xs text-info-foreground hover:bg-accent"
          >
            <SparklesIcon className="size-3" />
            {column.step?.model ?? "Step"}
            {!column.events && column.step?.advance === "when_done" && <MoveRightIcon aria-label="then the next column" className="size-3" />}
          </button>
        )}
        {column.gate && (
          <button
            type="button"
            onClick={props.onGate}
            title={gateTitle(column.gate)}
            className="flex items-center gap-1 rounded-md px-1 text-xs text-muted-foreground hover:bg-accent"
          >
            <ShieldCheckIcon className="size-3" />
            {column.gate.agent ? "Agent, then " : ""}
            {column.gate.required}
          </button>
        )}
        <Menu>
          <MenuTrigger render={<Button size="icon-micro" variant="ghost-muted" className="ms-auto" aria-label={`${column.name} actions`} />}>
            <EllipsisIcon />
          </MenuTrigger>
          <MenuPopup align="end">
            <MenuItem onClick={() => setRenaming(column.name)}>
              <PencilIcon /> Rename column
            </MenuItem>
            <MenuItem onClick={props.onStep}>
              <SparklesIcon /> {column.step || column.events ? "Edit step" : "Add step"}
            </MenuItem>
            <MenuItem onClick={props.onGate}>
              <ShieldCheckIcon /> {column.gate ? "Edit gate" : "Add gate"}
            </MenuItem>
            <MenuItem onClick={props.onRules}>
              <GitMergeIcon /> Pull request rules
            </MenuItem>
            {props.onLinear && (
              <MenuItem onClick={props.onLinear}>
                <CircleDotIcon /> Linear states
              </MenuItem>
            )}
            {!props.first && (
              <MenuItem onClick={() => props.onColumn({ position: column.position - 1 })}>
                <ArrowLeftIcon /> Move left
              </MenuItem>
            )}
            {!props.last && (
              <MenuItem onClick={() => props.onColumn({ position: column.position + 1 })}>
                <ArrowRightIcon /> Move right
              </MenuItem>
            )}
            <MenuSeparator />
            <MenuItem variant="destructive" disabled={cards.length > 0} onClick={() => props.onColumn("delete")}>
              <Trash2Icon /> Delete column
            </MenuItem>
          </MenuPopup>
        </Menu>
      </header>
      <SortableContext items={cards.map((c) => c.id)} strategy={verticalListSortingStrategy}>
        <ul ref={drop.setNodeRef} aria-label={`${column.name} cards`} className="flex min-h-16 flex-1 flex-col gap-2 overflow-y-auto p-0.5 pb-4">
          {cards.map((c) => (
            <SortableCard key={c.id} {...props} card={c} />
          ))}
          {cards.length === 0 && <li className="list-none rounded-lg border border-dashed px-3 py-4 text-center text-xs text-muted-foreground">No cards</li>}
        </ul>
      </SortableContext>
    </section>
  );
}

function SortableCard(props: Parameters<typeof Lane>[0] & { card: Card }) {
  const { card } = props;
  const sortable = useSortable({ id: card.id });
  const navigate = useNavigate();
  const open = () => {
    if (card.thread) void navigate({ to: "/projects/$projectId/threads/$threadId", params: { projectId: props.projectId, threadId: card.thread.id } });
    else props.onEdit(card);
  };
  return (
    <li
      ref={sortable.setNodeRef}
      {...sortable.attributes}
      {...sortable.listeners}
      style={{ transform: CSS.Translate.toString(sortable.transform), transition: sortable.transition }}
      className={cn("group/card relative list-none outline-none", sortable.isDragging && "opacity-40")}
      onKeyDown={(e) => {
        sortable.listeners?.onKeyDown?.(e);
        if (e.key === "Enter" && !e.defaultPrevented) open();
      }}
    >
      <div role="button" tabIndex={-1} onClick={open} className="cursor-pointer">
        <CardBody card={card} column={props.column} now={props.now} />
      </div>
      <span className="absolute top-1.5 right-1.5 opacity-0 group-hover/card:opacity-100 focus-within:opacity-100 pointer-coarse:opacity-100">
        <Menu>
          <MenuTrigger
            render={<Button size="icon-micro" variant="ghost-muted" aria-label={`${card.title} actions`} onPointerDown={(e) => e.stopPropagation()} />}
          >
            <EllipsisIcon />
          </MenuTrigger>
          <MenuPopup align="end">
            {card.thread && (
              <MenuItem onClick={open}>
                <ExternalLinkIcon /> Open thread
              </MenuItem>
            )}
            <MenuItem onClick={() => props.onEdit(card)}>
              <PencilIcon /> Edit card
            </MenuItem>
            {!card.thread && (
              <MenuItem onClick={() => props.onCardAction(card, "start")}>
                <PlayIcon /> Start
              </MenuItem>
            )}
            {card.review?.can_decide && (
              <>
                <MenuItem onClick={() => props.onReview(card, "approve")}>
                  <CheckIcon /> Approve
                </MenuItem>
                <MenuItem onClick={() => props.onReview(card, "request_changes")}>
                  <MessageSquareWarningIcon /> Request changes…
                </MenuItem>
              </>
            )}
            {card.review?.can_force && (
              <MenuSub>
                <MenuSubTrigger>
                  <ShieldOffIcon /> Force past gate to
                </MenuSubTrigger>
                <MenuSubPopup>
                  {props.columns
                    .filter((c) => c.id !== card.column)
                    .map((c) => (
                      <MenuItem key={c.id} onClick={() => props.onMove(card, c.id, undefined, true)}>
                        {c.name}
                      </MenuItem>
                    ))}
                </MenuSubPopup>
              </MenuSub>
            )}
            <MenuItem onClick={() => props.onDepend(card)}>
              <LinkIcon /> Dependencies…
            </MenuItem>
            {card.issue && (
              <MenuItem render={<a href={card.issue.url} target="_blank" rel="noreferrer" />}>
                <CircleDotIcon /> Open issue
              </MenuItem>
            )}
            {card.issue?.kind === "github" && (
              <MenuItem onClick={() => props.onIssue(card, { open: card.issue!.state === "closed" })}>
                <CircleDotIcon /> {card.issue.state === "closed" ? "Reopen issue" : "Close issue"}
              </MenuItem>
            )}
            {card.issue?.kind === "linear" && (
              <MenuSub>
                <MenuSubTrigger>
                  <CircleDotIcon /> Issue state
                </MenuSubTrigger>
                <MenuSubPopup>
                  <LinearStateItems project={props.projectId} issueKey={card.issue.key} current={card.issue.state} onPick={(state) => props.onIssue(card, { state })} />
                </MenuSubPopup>
              </MenuSub>
            )}
            <MenuSub>
              <MenuSubTrigger>
                <MoveRightIcon /> Move to
              </MenuSubTrigger>
              <MenuSubPopup>
                {props.columns
                  .filter((c) => c.id !== card.column)
                  .map((c) => (
                    <MenuItem key={c.id} onClick={() => props.onMove(card, c.id)}>
                      {c.name}
                    </MenuItem>
                  ))}
              </MenuSubPopup>
            </MenuSub>
            <MenuSeparator />
            <MenuItem variant="destructive" onClick={() => props.onCardAction(card, "remove")}>
              <XIcon /> Remove from board
            </MenuItem>
          </MenuPopup>
        </Menu>
      </span>
    </li>
  );
}

function CardBody({ card, column, now, lifted }: { card: Card; column: BoardColumn | undefined; now: number; lifted?: boolean }) {
  const status = cardStatus(card, now);
  const step = stepLabel(card, column);
  const t = card.thread;
  return (
    <article
      aria-label={card.title}
      className={cn(
        "rounded-lg border bg-card px-3 py-2.5 text-sm shadow-xs/5 transition-colors hover:border-ring/40",
        lifted && "rotate-1 shadow-lg",
        t?.status === "archived" && "opacity-60",
      )}
    >
      <div className="flex items-start gap-1.5 pe-6">
        {t?.unread && <span aria-label="Unread" className="mt-1.5 size-1.5 shrink-0 rounded-full bg-info" />}
        <h3 className="min-w-0 flex-1 font-medium leading-snug break-words">{card.title}</h3>
      </div>
      {!t && card.description && <p className="mt-1 line-clamp-2 text-xs text-muted-foreground">{card.description}</p>}
      {card.issue && (
        <p className="mt-1 flex min-w-0 items-center gap-1 text-xs text-muted-foreground">
          <CircleDotIcon className={cn("size-3 shrink-0", card.issue.state === "closed" ? "text-violet-600 dark:text-violet-300/90" : "text-success-foreground")} />
          <span className="shrink-0">{card.issue.key}</span>
          {card.thread && card.issue.title !== card.title && <span className="truncate">· {card.issue.title}</span>}
          {card.issue.closed && <span className="shrink-0 font-medium text-warning-foreground">· Issue closed</span>}
        </p>
      )}
      {(card.depends_on ?? []).some((d) => !d.done) && (
        <p className="mt-1 line-clamp-2 text-xs text-muted-foreground">
          <span className="font-medium">Waiting for</span>{" "}
          {(card.depends_on ?? [])
            .filter((d) => !d.done)
            .map((d) => d.title)
            .join(", ")}
        </p>
      )}
      {card.blocked && (
        <p className="mt-1 line-clamp-3 text-xs text-warning-foreground">
          <span className="font-medium">Blocked:</span> {card.blocked}
        </p>
      )}
      <div className="mt-2 flex flex-wrap items-center gap-x-2 gap-y-1 text-xs text-muted-foreground">
        {status && <span className={cn("font-medium", status.tone)}>{status.label}</span>}
        {card.queued && <span className="font-medium">Queued</span>}
        {card.review && (
          <span
            className={cn("flex items-center gap-0.5", card.review.state === "changes_requested" ? "text-warning-foreground" : card.review.can_decide ? "text-info-foreground" : "")}
            title={card.review.waiting_on?.length ? `Waiting on ${card.review.waiting_on.join(", ")}` : undefined}
          >
            <ShieldCheckIcon className="size-3" />
            {reviewLabel(card.review)}
          </span>
        )}
        {step && (
          <span className="text-info-foreground" title={card.step_summary ?? undefined}>
            {step}
          </span>
        )}
        {!step && card.step_summary && !card.blocked && (
          <span className="truncate" title={card.step_summary}>
            {card.step_summary}
          </span>
        )}
        {t?.status === "archived" && <span>Archived</span>}
        {t?.model && (
          <span className="truncate font-mono">
            {t.model}
            {t.effort ? ` · ${t.effort}` : ""}
          </span>
        )}
        {(card.pull_requests ?? []).map((pr) => (
          <span
            key={`${pr.repo}#${pr.number}`}
            title={[pr.repo, pr.state, pr.checks && `checks ${pr.checks}`].filter(Boolean).join(" · ")}
            className={cn(
              "flex items-center gap-0.5",
              pr.state === "merged" && "text-violet-600 dark:text-violet-300/90",
              pr.state === "closed" && "text-muted-foreground/70 line-through",
            )}
          >
            {pr.state === "merged" ? <GitMergeIcon className="size-3" /> : <GitPullRequestIcon className="size-3" />}#{pr.number}
            {pr.checks === "failing" && <XIcon aria-label="checks failing" className="size-3 text-error-foreground" />}
            {pr.checks === "passing" && <CheckIcon aria-label="checks passing" className="size-3 text-success-foreground" />}
            {pr.checks === "pending" && <span aria-label="checks pending" className="size-1.5 rounded-full bg-warning" />}
          </span>
        ))}
        {t && <span className="ms-auto tabular-nums">{shortAgo(t.last_activity_at, now)}</span>}
      </div>
    </article>
  );
}

function CardDialog({
  p,
  card,
  columns,
  onClose,
  onDone,
}: {
  p: Path;
  card: Card | "new" | null;
  columns: BoardColumn[];
  onClose(): void;
  onDone(): void;
}) {
  const existing = card && card !== "new" ? card : null;
  const [title, setTitle] = useState(existing?.title ?? "");
  const [description, setDescription] = useState(existing?.description ?? "");
  const [column, setColumn] = useState(existing?.column ?? columns[0]?.id ?? "");
  const [search, setSearch] = useState("");
  const [issue, setIssue] = useState<IssueHit | null>(null);
  const hits = useQuery({
    queryKey: ["issues", p.project, search.trim()],
    queryFn: () => call(api.GET("/v1/projects/{project}/issues", { params: { path: { project: p.project }, query: { q: search.trim() } } })),
    enabled: !existing && search.trim().length >= 2 && !issue,
  });
  const save = useMutation({
    mutationFn: async (start: boolean) => {
      const body = { title: title.trim(), description };
      if (!existing) {
        const made = await call(
          api.POST("/v1/projects/{project}/boards/{board}/cards", {
            ...path(p),
            body: issue ? { issue: issue.issue, column, ...(title.trim() !== issue.title ? { title: title.trim() } : {}) } : { ...body, column },
          }),
        );
        if (made.step_error) notify(`Added, but the column's step wasn't sent: ${made.step_error}`);
        if (start && !made.card.thread)
          await call(api.POST("/v1/projects/{project}/boards/{board}/cards/{card}/start", { params: { path: { ...p, card: made.card.id } } }));
        return;
      }
      await call(api.PATCH("/v1/projects/{project}/boards/{board}/cards/{card}", { params: { path: { ...p, card: existing.id } }, body }));
      if (start) await call(api.POST("/v1/projects/{project}/boards/{board}/cards/{card}/start", { params: { path: { ...p, card: existing.id } } }));
    },
    onSuccess: () => onClose(),
    onSettled: onDone,
  });
  const ready = title.trim().length > 0 || issue !== null;
  const stepped = startsOnEntry(columns.find((c) => c.id === column));
  return (
    <Dialog open={card !== null} onOpenChange={(o) => !o && onClose()}>
      <DialogPopup className="max-w-lg">
        <form
          className="contents"
          onSubmit={(e) => {
            e.preventDefault();
            if (ready) save.mutate(false);
          }}
        >
          <DialogHeader>
            <DialogTitle>{existing ? "Edit card" : "Add card"}</DialogTitle>
            <DialogDescription>
              {existing?.thread
                ? "Its thread keeps its own title."
                : stepped
                  ? "A draft entering a column with a step starts its thread with the step's prompt."
                  : "A draft until it starts: then a thread, its first message the title and description."}
            </DialogDescription>
          </DialogHeader>
          <DialogPanel className="flex flex-col gap-3">
            {!existing && (
              <div className="flex flex-col gap-1">
                {issue ? (
                  <p className="flex items-center gap-2 text-xs text-muted-foreground">
                    From {issue.key}
                    <Button type="button" size="xs" variant="ghost" onClick={() => setIssue(null)}>
                      Not from an issue
                    </Button>
                  </p>
                ) : (
                  <Input aria-label="From an issue" placeholder="From an issue: search the project's repositories…" value={search} onChange={(e) => setSearch(e.target.value)} />
                )}
                {!issue && (hits.data ?? []).length > 0 && (
                  <ul aria-label="Issues" className="flex max-h-40 flex-col overflow-y-auto rounded-md border">
                    {(hits.data ?? []).map((h) => (
                      <li key={h.key}>
                        <button
                          type="button"
                          className="w-full px-2 py-1 text-left text-sm hover:bg-accent"
                          onClick={() => {
                            setIssue(h);
                            setTitle(h.title);
                            setDescription("");
                          }}
                        >
                          <span className="text-muted-foreground">{h.key}</span> {h.title}
                        </button>
                      </li>
                    ))}
                  </ul>
                )}
              </div>
            )}
            <Input autoFocus aria-label="Title" placeholder="What needs doing" value={title} onChange={(e) => setTitle(e.target.value)} />
            {!issue && (
              <Textarea aria-label="Description" placeholder="Details, in Markdown" rows={6} value={description} onChange={(e) => setDescription(e.target.value)} />
            )}
            {!existing && columns.length > 1 && (
              <Choice label="Column" value={column} options={columns.map((c) => [c.id, c.name] as const)} onChange={setColumn} />
            )}
            {save.isError && <p className="text-xs text-destructive-foreground">{errorMessage(save.error)}</p>}
          </DialogPanel>
          <DialogFooter>
            <Button type="button" variant="ghost" onClick={onClose}>
              Cancel
            </Button>
            {!existing?.thread && !(stepped && !existing) && (
              <Button type="button" variant="outline" disabled={!ready || save.isPending} onClick={() => save.mutate(true)}>
                <PlayIcon /> {existing ? "Save and start" : "Add and start"}
              </Button>
            )}
            <Button type="submit" disabled={!ready || save.isPending}>
              {existing ? "Save" : "Add card"}
            </Button>
          </DialogFooter>
        </form>
      </DialogPopup>
    </Dialog>
  );
}

const EFFORTS = [
  ["default", "Thread's effort"],
  ["low", "Low"],
  ["medium", "Medium"],
  ["high", "High"],
  ["xhigh", "Extra high"],
  ["max", "Max"],
] as const;

function StepDialog({ p, column, columns, onClose, onDone }: { p: Path; column: BoardColumn | null; columns: BoardColumn[]; onClose(): void; onDone(): void }) {
  const s = column?.step;
  const [prompt, setPrompt] = useState(s?.prompt ?? "");
  const [model, setModel] = useState(s?.model ?? "");
  const [effort, setEffort] = useState<string>(s?.effort ?? "default");
  const [access, setAccess] = useState<string>(s?.access ?? "default");
  const [advance, setAdvance] = useState<string>(s?.advance ?? "manual");
  const [events, setEvents] = useState<WorkflowEvents | null>(column?.events ?? null);
  const save = useMutation({
    mutationFn: (step: Step | null) =>
      call(api.PATCH("/v1/projects/{project}/boards/{board}/columns/{column}", { params: { path: { ...p, column: column!.id } }, body: { step, ...(events || column?.events ? { events } : {}) } })),
    onSuccess: () => onClose(),
    onSettled: onDone,
  });
  const ref = useRef<HTMLTextAreaElement>(null);
  const step = (): Step => ({
    prompt: prompt.trim(),
    model: model.trim() || undefined,
    effort: effort === "default" ? undefined : (effort as Step["effort"]),
    access: access === "default" ? undefined : (access as Step["access"]),
    advance: advance as Step["advance"],
  });
  return (
    <Dialog open={column !== null} onOpenChange={(o) => !o && onClose()}>
      <DialogPopup className="max-w-lg">
        <form
          className="contents"
          onSubmit={(e) => {
            e.preventDefault();
            if (prompt.trim() || events || column?.events) save.mutate(prompt.trim() ? step() : null);
          }}
        >
          <DialogHeader>
            <DialogTitle>{column?.name} step</DialogTitle>
            <DialogDescription>Set the agent prompt and the actions that move work through this column.</DialogDescription>
          </DialogHeader>
          <DialogPanel className="flex flex-col gap-3">
            <Textarea ref={ref} autoFocus aria-label="Prompt" rows={7} placeholder="Plan this work…" value={prompt} onChange={(e) => setPrompt(e.target.value)} />
            <Input aria-label="Model" placeholder="Model (the thread's by default)" value={model} onChange={(e) => setModel(e.target.value)} />
            <div className="flex flex-wrap gap-2">
              <Choice label="Effort" value={effort} options={EFFORTS} onChange={setEffort} />
              <Choice
                label="Access"
                value={access}
                options={[
                  ["default", "Default access"],
                  ["supervised", "Supervised"],
                  ["full", "Full access"],
                ]}
                onChange={setAccess}
              />
              {!events && <Choice
                label="When done"
                value={advance}
                options={[
                  ["manual", "Stay until moved"],
                  ["when_done", "Move to next column"],
                ]}
                onChange={setAdvance}
              />}
            </div>
            <label className="flex items-center gap-2 text-sm">
              <input type="checkbox" checked={events !== null} onChange={(e) => setEvents(e.target.checked ? {
                ...emptyEvents(), on_enter: prompt.trim() ? [{ type: "auto_start_agent" }] : [],
                on_turn_complete: advance === "when_done" ? [{ type: "move_to_next" }] : [],
              } : null)} />
              Configure workflow events
            </label>
            {events && <WorkflowEventsEditor value={events} onChange={setEvents} columns={columns} column={column!.id} />}
            {!events && <p className="text-xs text-muted-foreground">The prompt runs whenever a card enters this column.</p>}
            {save.isError && <p className="text-xs text-destructive-foreground">{errorMessage(save.error)}</p>}
          </DialogPanel>
          <DialogFooter>
            {s && (
              <Button type="button" variant="ghost-destructive" className="me-auto" disabled={save.isPending} onClick={() => save.mutate(null)}>
                {events ? "Remove prompt" : "Remove step"}
              </Button>
            )}
            <Button type="button" variant="ghost" onClick={onClose}>
              Cancel
            </Button>
            <Button type="submit" disabled={(!prompt.trim() && !events && !column?.events) || save.isPending}>
              Save step
            </Button>
          </DialogFooter>
        </form>
      </DialogPopup>
    </Dialog>
  );
}

function gateTitle(g: ColumnGate): string {
  const who = g.approvers ? `${g.approvers.length} named approver${g.approvers.length === 1 ? "" : "s"}` : "any editor";
  return `Gate: ${g.required} approval${g.required === 1 ? "" : "s"} from ${who}${g.agent ? ", after an agent review" : ""}`;
}

function GateDialog({ p, column, onClose, onDone }: { p: Path; column: BoardColumn | null; onClose(): void; onDone(): void }) {
  const g = column?.gate;
  const members = useQuery({ ...projectMembersQuery(p.project), enabled: column !== null }).data ?? [];
  const editors = members.filter((m) => m.role === "editor" || m.role === "owner");
  const [named, setNamed] = useState(!!g?.approvers);
  const [approvers, setApprovers] = useState<string[]>(g?.approvers ?? []);
  const [required, setRequired] = useState(String(g?.required ?? 1));
  const [agent, setAgent] = useState(!!g?.agent);
  const [prompt, setPrompt] = useState(g?.agent?.prompt ?? "");
  const [model, setModel] = useState(g?.agent?.model ?? "");
  const save = useMutation({
    mutationFn: (gate: ColumnGate | null) =>
      call(api.PATCH("/v1/projects/{project}/boards/{board}/columns/{column}", { params: { path: { ...p, column: column!.id } }, body: { gate } })),
    onSuccess: () => onClose(),
    onSettled: onDone,
  });
  const n = Number.parseInt(required, 10);
  const valid = n >= 1 && (!named || (approvers.length > 0 && n <= approvers.length)) && (!agent || prompt.trim() !== "");
  const gate = (): ColumnGate => ({
    required: n,
    ...(named ? { approvers } : {}),
    ...(agent ? { agent: { prompt: prompt.trim(), ...(model.trim() ? { model: model.trim() } : {}) } } : {}),
  });
  return (
    <Dialog open={column !== null} onOpenChange={(o) => !o && onClose()}>
      <DialogPopup className="max-w-lg">
        <form
          className="contents"
          onSubmit={(e) => {
            e.preventDefault();
            if (valid) save.mutate(gate());
          }}
        >
          <DialogHeader>
            <DialogTitle>{column?.name} gate</DialogTitle>
            <DialogDescription>
              Cards stay in this column until they're approved: when its step is done, or as they enter it without one. Whoever made or moved a card in doesn't
              approve it.
            </DialogDescription>
          </DialogHeader>
          <DialogPanel className="flex flex-col gap-3">
            <Choice
              label="Approvers"
              value={named ? "named" : "editors"}
              options={[
                ["editors", "Any editor"],
                ["named", "These people"],
              ]}
              onChange={(v) => setNamed(v === "named")}
              className="w-full"
            />
            {named && (
              <ul aria-label="Approvers" className="flex flex-col gap-1">
                {editors.map((m) => (
                  <li key={m.user_id}>
                    <label className="flex items-center gap-2 text-sm">
                      <input
                        type="checkbox"
                        checked={approvers.includes(m.user_id)}
                        onChange={(e) => setApprovers(e.target.checked ? [...approvers, m.user_id] : approvers.filter((a) => a !== m.user_id))}
                      />
                      {m.name}
                    </label>
                  </li>
                ))}
              </ul>
            )}
            <label className="flex items-center gap-2 text-sm">
              Approvals needed
              <Input aria-label="Approvals needed" type="number" min={1} className="w-20" value={required} onChange={(e) => setRequired(e.target.value)} />
            </label>
            <label className="flex items-center gap-2 text-sm">
              <Switch aria-label="Agent review first" checked={agent} onCheckedChange={setAgent} />
              Agent review first
            </label>
            {agent && (
              <>
                <Textarea aria-label="Review prompt" rows={5} placeholder="Check it builds, has tests, and does what the card asks…" value={prompt} onChange={(e) => setPrompt(e.target.value)} />
                <Input aria-label="Reviewer model" placeholder="Model (the card's thread's by default)" value={model} onChange={(e) => setModel(e.target.value)} />
              </>
            )}
            {save.isError && <p className="text-xs text-destructive-foreground">{errorMessage(save.error)}</p>}
          </DialogPanel>
          <DialogFooter>
            {g && (
              <Button type="button" variant="ghost-destructive" className="me-auto" disabled={save.isPending} onClick={() => save.mutate(null)}>
                Remove gate
              </Button>
            )}
            <Button type="button" variant="ghost" onClick={onClose}>
              Cancel
            </Button>
            <Button type="submit" disabled={!valid || save.isPending}>
              Save gate
            </Button>
          </DialogFooter>
        </form>
      </DialogPopup>
    </Dialog>
  );
}

function RulesDialog({ p, column, columns, onClose, onDone }: { p: Path; column: BoardColumn | null; columns: BoardColumn[]; onClose(): void; onDone(): void }) {
  const [merged, setMerged] = useState(column?.on_merged ?? "stay");
  const [closed, setClosed] = useState(column?.on_closed ?? "stay");
  const others = columns.filter((c) => c.id !== column?.id);
  const options: [string, string][] = [["stay", "Stay"], ...others.map((c): [string, string] => [c.id, c.name])];
  const save = useMutation({
    mutationFn: () =>
      call(
        api.PATCH("/v1/projects/{project}/boards/{board}/columns/{column}", {
          params: { path: { ...p, column: column!.id } },
          body: { on_merged: merged === "stay" ? null : merged, on_closed: closed === "stay" ? null : closed },
        }),
      ),
    onSuccess: () => onClose(),
    onSettled: onDone,
  });
  return (
    <Dialog open={column !== null} onOpenChange={(o) => !o && onClose()}>
      <DialogPopup className="max-w-md">
        <form
          className="contents"
          onSubmit={(e) => {
            e.preventDefault();
            save.mutate();
          }}
        >
          <DialogHeader>
            <DialogTitle>{column?.name} pull request rules</DialogTitle>
            <DialogDescription>Where its cards go once their thread's pull requests are all merged, or all closed, on GitHub. A merge passes the column's gate.</DialogDescription>
          </DialogHeader>
          <DialogPanel className="flex flex-col gap-3">
            <Choice label="When merged" value={merged} options={options} onChange={setMerged} className="w-full" />
            <Choice label="When closed" value={closed} options={options} onChange={setClosed} className="w-full" />
            {save.isError && <p className="text-xs text-destructive-foreground">{errorMessage(save.error)}</p>}
          </DialogPanel>
          <DialogFooter>
            <Button type="button" variant="ghost" onClick={onClose}>
              Cancel
            </Button>
            <Button type="submit" disabled={save.isPending}>
              Save rules
            </Button>
          </DialogFooter>
        </form>
      </DialogPopup>
    </Dialog>
  );
}

const linearTeamsQuery = (project: string) => ({
  queryKey: ["projects", project, "linear-teams"],
  queryFn: () => call(api.GET("/v1/projects/{project}/linear-teams", { params: { path: { project } } })),
  staleTime: 60_000,
});

const linearStatesQuery = (project: string, team: string) => ({
  queryKey: ["projects", project, "linear-teams", team, "states"],
  queryFn: () => call(api.GET("/v1/projects/{project}/linear-teams/{team}/states", { params: { path: { project, team } } })),
  staleTime: 60_000,
});

/** A Linear card's team's states, to move its issue to one. */
function LinearStateItems({ project, issueKey, current, onPick }: { project: string; issueKey: string; current: string; onPick(state: string): void }) {
  const team = issueKey.includes("-") ? issueKey.slice(0, issueKey.lastIndexOf("-")) : issueKey;
  const states = useQuery(linearStatesQuery(project, team));
  if (states.isPending) return <MenuItem disabled>Loading…</MenuItem>;
  return (
    <>
      {(states.data ?? []).map((st) => (
        <MenuItem key={st.id} disabled={st.name === current} onClick={() => onPick(st.id)}>
          {st.name === current && <CheckIcon />} {st.name}
        </MenuItem>
      ))}
    </>
  );
}

/** Where a column moves its Linear cards' issues, per team. */
function LinearStatesDialog({ p, column, teams, onClose, onDone }: { p: Path; column: BoardColumn | null; teams: LinearTeam[]; onClose(): void; onDone(): void }) {
  const [chosen, setChosen] = useState<Record<string, string>>(() => ({ ...(column?.linear_states ?? {}) }));
  const save = useMutation({
    mutationFn: () => {
      const linear_states = Object.fromEntries(Object.entries(chosen).filter(([, v]) => v && v !== "none"));
      return call(api.PATCH("/v1/projects/{project}/boards/{board}/columns/{column}", { params: { path: { ...p, column: column!.id } }, body: { linear_states } }));
    },
    onSuccess: () => onClose(),
    onSettled: onDone,
  });
  return (
    <Dialog open={column !== null} onOpenChange={(o) => !o && onClose()}>
      <DialogPopup className="max-w-md">
        <form
          className="contents"
          onSubmit={(e) => {
            e.preventDefault();
            save.mutate();
          }}
        >
          <DialogHeader>
            <DialogTitle>{column?.name} Linear states</DialogTitle>
            <DialogDescription>When a card from a Linear issue enters this column, its issue moves to this state, as the app. A state changed in Linear doesn't move the card.</DialogDescription>
          </DialogHeader>
          <DialogPanel className="flex flex-col gap-3">
            {teams.map((t) => (
              <TeamState key={t.id} project={p.project} team={t} value={chosen[t.id] ?? "none"} onChange={(v) => setChosen({ ...chosen, [t.id]: v })} />
            ))}
            {save.isError && <p className="text-xs text-destructive-foreground">{errorMessage(save.error)}</p>}
          </DialogPanel>
          <DialogFooter>
            <Button type="button" variant="ghost" onClick={onClose}>
              Cancel
            </Button>
            <Button type="submit" disabled={save.isPending}>
              Save states
            </Button>
          </DialogFooter>
        </form>
      </DialogPopup>
    </Dialog>
  );
}

function TeamState({ project, team, value, onChange }: { project: string; team: LinearTeam; value: string; onChange(v: string): void }) {
  const states = useQuery(linearStatesQuery(project, team.id)).data ?? [];
  return (
    <Choice
      label={`${team.key} state`}
      value={value}
      options={[["none", `${team.key}: leave as it is`], ...states.map((st): [string, string] => [st.id, `${team.key}: ${st.name}`])]}
      onChange={onChange}
      className="w-full"
    />
  );
}

function DependenciesDialog({ p, card, cards, onClose, onDone }: { p: Path; card: Card | null; cards: Card[]; onClose(): void; onDone(): void }) {
  const [adding, setAdding] = useState("");
  const deps = card?.depends_on ?? [];
  const choices = cards.filter((c) => c.id !== card?.id && !deps.some((d) => d.card === c.id));
  const change = useMutation({
    mutationFn: ({ on, remove }: { on: string; remove?: boolean }) =>
      remove
        ? call(api.DELETE("/v1/projects/{project}/boards/{board}/cards/{card}/dependencies/{on}", { params: { path: { ...p, card: card!.id, on } } }))
        : call(api.POST("/v1/projects/{project}/boards/{board}/cards/{card}/dependencies", { params: { path: { ...p, card: card!.id } }, body: { on } })),
    onSuccess: () => setAdding(""),
    onSettled: onDone,
  });
  return (
    <Dialog open={card !== null} onOpenChange={(o) => !o && onClose()}>
      <DialogPopup className="max-w-md">
        <DialogHeader>
          <DialogTitle>Dependencies</DialogTitle>
          <DialogDescription>
            "{card?.title}" waits for these: until each is in its board's last column, it can't start or leave its column, and its column's step waits.
          </DialogDescription>
        </DialogHeader>
        <DialogPanel className="flex flex-col gap-3">
          {deps.length > 0 && (
            <ul aria-label="Waits for" className="flex flex-col gap-1">
              {deps.map((d) => (
                <li key={d.card} className="flex items-center gap-2 text-sm">
                  {d.done ? <CheckIcon aria-label="done" className="size-3.5 text-success-foreground" /> : <span className="size-3.5" />}
                  <span className="min-w-0 flex-1 truncate">{d.title}</span>
                  <Button size="xs" variant="ghost" aria-label={`Stop waiting for ${d.title}`} onClick={() => change.mutate({ on: d.card, remove: true })}>
                    <XIcon />
                  </Button>
                </li>
              ))}
            </ul>
          )}
          {choices.length > 0 && (
            <div className="flex items-center gap-2">
              <Choice
                label="Wait for"
                value={adding || "none"}
                options={[["none", "Wait for a card…"], ...choices.map((c): [string, string] => [c.id, c.title])]}
                onChange={(v) => setAdding(v === "none" ? "" : v)}
                className="min-w-0 flex-1"
              />
              <Button size="sm" disabled={!adding || change.isPending} onClick={() => change.mutate({ on: adding })}>
                Add
              </Button>
            </div>
          )}
          {change.isError && <p className="text-xs text-destructive-foreground">{errorMessage(change.error)}</p>}
        </DialogPanel>
        <DialogFooter>
          <Button variant="ghost" onClick={onClose}>
            Done
          </Button>
        </DialogFooter>
      </DialogPopup>
    </Dialog>
  );
}

function SourcesDialog({
  p,
  open,
  columns,
  onOpenChange,
  onDone,
}: {
  p: Path;
  open: boolean;
  columns: BoardColumn[];
  onOpenChange(o: boolean): void;
  onDone(): void;
}) {
  const qc = useQueryClient();
  const key = ["boards", p.project, p.board, "sources"];
  const list = useQuery({
    queryKey: key,
    queryFn: () => call(api.GET("/v1/projects/{project}/boards/{board}/sources", path(p))),
    enabled: open,
  });
  const repos = useQuery({
    queryKey: ["projects", p.project, "repos"],
    queryFn: () => call(api.GET("/v1/projects/{project}/repos", { params: { path: { project: p.project } } })),
    enabled: open,
  }).data ?? [];
  const teams =
    useQuery({
      queryKey: ["projects", p.project, "linear-teams"],
      queryFn: () => call(api.GET("/v1/projects/{project}/linear-teams", { params: { path: { project: p.project } } })),
      enabled: open,
    }).data ?? [];
  const froms: [string, string][] = [
    ...repos.map((r): [string, string] => [`github:${r.repo}`, r.repo]),
    ...teams.map((t): [string, string] => [`linear:${t.id}`, `${t.key} · ${t.name} (Linear)`]),
  ];
  const [repo, setRepo] = useState("");
  const from = repo || froms[0]?.[0] || "";
  const sourceName = (s: Source) => {
    const f = s.filter;
    if (f.kind === "github") return f.repo;
    return teams.find((t) => t.id === f.team)?.key ?? f.team;
  };
  const [labels, setLabels] = useState("");
  const [column, setColumn] = useState("first");
  const [most, setMost] = useState("3");
  const refresh = () => {
    void qc.invalidateQueries({ queryKey: key });
    onDone();
  };
  const add = useMutation({
    mutationFn: () =>
      call(
        api.POST("/v1/projects/{project}/boards/{board}/sources", {
          ...path(p),
          body: {
            filter: from.startsWith("linear:")
              ? { kind: "linear", team: from.slice("linear:".length), labels: labels.split(",").map((l) => l.trim()).filter(Boolean) }
              : { kind: "github", repo: from.slice("github:".length), labels: labels.split(",").map((l) => l.trim()).filter(Boolean) },
            ...(column === "first" ? {} : { column }),
            max_in_flight: Number.parseInt(most, 10) || 3,
          },
        }),
      ),
    onSuccess: () => setLabels(""),
    onSettled: refresh,
  });
  const act = useMutation({
    mutationFn: ({ source, what }: { source: Source; what: "sync" | "remove" | "toggle" }) =>
      what === "sync"
        ? call(api.POST("/v1/projects/{project}/boards/{board}/sources/{source}/sync", { params: { path: { ...p, source: source.id } } }))
        : what === "remove"
          ? call(api.DELETE("/v1/projects/{project}/boards/{board}/sources/{source}", { params: { path: { ...p, source: source.id } } }))
          : call(api.PATCH("/v1/projects/{project}/boards/{board}/sources/{source}", { params: { path: { ...p, source: source.id } }, body: { enabled: !source.enabled } })),
    onError: (e) => notify(`Failed to change the source: ${errorMessage(e)}`),
    onSettled: refresh,
  });
  const name = (id: string | null | undefined) => columns.find((c) => c.id === id)?.name ?? columns[0]?.name ?? "";
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogPopup className="max-w-lg">
        <DialogHeader>
          <DialogTitle>Sources</DialogTitle>
          <DialogDescription>
            GitHub or Linear issues that become this board's cards, as you: drafts, or started in a column with a step, a few at a time. Their threads are supervised, since issue
            text comes from outside.
          </DialogDescription>
        </DialogHeader>
        <DialogPanel className="flex flex-col gap-3">
          {(list.data ?? []).length > 0 && (
            <ul aria-label="Board sources" className="flex flex-col gap-2">
              {(list.data ?? []).map((s) => (
                <li key={s.id} aria-label={sourceName(s)} className="flex flex-col gap-1 rounded-md border px-2.5 py-2 text-sm">
                  <div className="flex items-center gap-2">
                    <span className="min-w-0 flex-1 truncate font-medium">
                      {sourceName(s)}
                      {(s.filter.labels ?? []).length > 0 && <span className="font-normal text-muted-foreground"> · {(s.filter.labels ?? []).join(", ")}</span>}
                    </span>
                    <Switch size="sm" aria-label={`${sourceName(s)} on`} checked={s.enabled} onCheckedChange={() => act.mutate({ source: s, what: "toggle" })} />
                    <Button size="xs" variant="ghost" onClick={() => act.mutate({ source: s, what: "sync" })}>
                      Sync now
                    </Button>
                    <Button size="xs" variant="ghost" aria-label={`Remove ${sourceName(s)}`} onClick={() => act.mutate({ source: s, what: "remove" })}>
                      <XIcon />
                    </Button>
                  </div>
                  <p className="text-xs text-muted-foreground">
                    Into {name(s.column)}, at most {s.max_in_flight} at once, as {s.created_by ?? "someone"}
                    {s.synced_at ? ` · synced ${shortAgo(s.synced_at, Date.now())} ago` : " · not synced yet"}
                  </p>
                  {s.error && <p className="text-xs text-destructive-foreground">{s.error}</p>}
                </li>
              ))}
            </ul>
          )}
          {froms.length === 0 ? (
            <p className="text-xs text-muted-foreground">Add a GitHub repository or a Linear team to the project in its settings first.</p>
          ) : (
            <form
              className="flex flex-col gap-2"
              onSubmit={(e) => {
                e.preventDefault();
                add.mutate();
              }}
            >
              <Choice label="From" value={from} options={froms} onChange={setRepo} className="w-full" />
              <Input aria-label="Labels" placeholder="Labels, all of them (comma-separated)" value={labels} onChange={(e) => setLabels(e.target.value)} />
              <div className="flex gap-2">
                <Choice
                  label="Into"
                  value={column}
                  options={[["first", `${columns[0]?.name ?? "First column"}`], ...columns.slice(1).map((c): [string, string] => [c.id, c.name])]}
                  onChange={setColumn}
                />
                <label className="flex items-center gap-2 text-sm">
                  At most
                  <Input aria-label="At most at once" type="number" min={1} max={50} className="w-16" value={most} onChange={(e) => setMost(e.target.value)} />
                  at once
                </label>
              </div>
              {add.isError && <p className="text-xs text-destructive-foreground">{errorMessage(add.error)}</p>}
              <Button type="submit" size="sm" className="self-end" disabled={add.isPending}>
                Add source
              </Button>
            </form>
          )}
        </DialogPanel>
      </DialogPopup>
    </Dialog>
  );
}

function AddColumnDialog({ p, open, onOpenChange, onDone }: { p: Path; open: boolean; onOpenChange(o: boolean): void; onDone(): void }) {
  const [name, setName] = useState("");
  const add = useMutation({
    mutationFn: () => call(api.POST("/v1/projects/{project}/boards/{board}/columns", { ...path(p), body: { name: name.trim() } })),
    onSuccess: () => {
      setName("");
      onOpenChange(false);
    },
    onSettled: onDone,
  });
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogPopup className="max-w-sm">
        <form
          className="contents"
          onSubmit={(e) => {
            e.preventDefault();
            if (name.trim()) add.mutate();
          }}
        >
          <DialogHeader>
            <DialogTitle>Add column</DialogTitle>
          </DialogHeader>
          <DialogPanel>
            <Input autoFocus aria-label="Column name" placeholder="QA" value={name} onChange={(e) => setName(e.target.value)} />
            {add.isError && <p className="mt-2 text-xs text-destructive-foreground">{errorMessage(add.error)}</p>}
          </DialogPanel>
          <DialogFooter>
            <Button type="button" variant="ghost" onClick={() => onOpenChange(false)}>
              Cancel
            </Button>
            <Button type="submit" disabled={!name.trim() || add.isPending}>
              Add column
            </Button>
          </DialogFooter>
        </form>
      </DialogPopup>
    </Dialog>
  );
}
