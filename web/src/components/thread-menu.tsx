import { useQueryClient } from "@tanstack/react-query";
import { useNavigate, useParams } from "@tanstack/react-router";
import {
  ArchiveIcon,
  CircleCheckIcon,
  ClockIcon,
  CopyIcon,
  GitForkIcon,
  HashIcon,
  LinkIcon,
  MailOpenIcon,
  MessageSquareIcon,
  PencilIcon,
  PinIcon,
  PinOffIcon,
  RefreshCwIcon,
  SquareKanbanIcon,
  TextSearchIcon,
  TimerIcon,
  Trash2Icon,
} from "lucide-react";
import { Fragment, type ReactNode, useState } from "react";
import { api, call, errorMessage } from "@/api/client";
import { threadsQuery } from "@/api/queries";
import type { Thread } from "@/api/types";
import { threadMention, threadUrl } from "@/lib/composer-menu";
import { desktop } from "@/lib/desktop";
import { requestFind } from "@/lib/find";
import {
  type ThreadActionId,
  type ThreadActionItem,
  type ThreadPatch,
  cached,
  inverse,
  offerUndo,
  patchThread,
  undoFor,
} from "@/lib/thread-actions";
import { snoozePresets } from "@/lib/thread-list";
import { ConfirmDialog } from "./confirm";
import { requestCustomSnooze } from "./custom-snooze";
import { DeleteThreadDialog } from "./delete-thread";
import { openAddToBoard } from "./add-to-board";
import { notify } from "./notices";
import { MenuCheckboxItem, MenuItem, MenuItemDetail, MenuSeparator, MenuShortcut, MenuSub, MenuSubPopup, MenuSubTrigger } from "./ui/menu";
import { showCopiedNotice } from "./ui/toast";

const ICONS: Partial<Record<ThreadActionId, ReactNode>> = {
  find: <TextSearchIcon />,
  pin: <PinIcon />,
  unpin: <PinOffIcon />,
  settle: <CircleCheckIcon />,
  unsettle: <CircleCheckIcon />,
  snooze: <ClockIcon />,
  wake: <ClockIcon />,
  rename: <PencilIcon />,
  "regenerate-title": <RefreshCwIcon />,
  "mark-unread": <MailOpenIcon />,
  "auto-settle": <TimerIcon />,
  copy: <CopyIcon />,
  "copy-link": <LinkIcon />,
  "copy-id": <HashIcon />,
  "copy-reference": <MessageSquareIcon />,
  fork: <GitForkIcon />,
  "add-to-board": <SquareKanbanIcon />,
  archive: <ArchiveIcon />,
  delete: <Trash2Icon />,
};

/** A thread menu's items (`threadActionItems`), in a `MenuPopup`. */
export function ThreadMenuItems({ items, onSelect }: { items: ThreadActionItem[]; onSelect(id: ThreadActionId): void }) {
  return items.map((item) => (
    <Fragment key={item.id}>
      {item.separatorBefore && <MenuSeparator />}
      {item.children ? (
        <MenuSub>
          <MenuSubTrigger disabled={item.disabled}>
            {ICONS[item.id]} {item.label}
          </MenuSubTrigger>
          <MenuSubPopup>
            {item.children.some((c) => c.checked !== undefined) ? (
              item.children.map((c) => (
                <MenuCheckboxItem key={c.id} checked={!!c.checked} disabled={c.disabled} onClick={() => onSelect(c.id)}>
                  {c.label}
                </MenuCheckboxItem>
              ))
            ) : (
              <ThreadMenuItems items={item.children} onSelect={onSelect} />
            )}
          </MenuSubPopup>
        </MenuSub>
      ) : (
        <MenuItem variant={item.destructive ? "destructive" : "default"} disabled={item.disabled} onClick={() => onSelect(item.id)}>
          {ICONS[item.id]} {item.label}
          {item.detail && <MenuItemDetail>{item.detail}</MenuItemDetail>}
          {item.shortcut && <MenuShortcut>{item.shortcut}</MenuShortcut>}
        </MenuItem>
      )}
    </Fragment>
  ));
}

function copy(text: string, what: string) {
  void (navigator.clipboard?.writeText(text) ?? Promise.reject(new Error("The clipboard isn't available.")))
    .then(() => showCopiedNotice(`${what} copied`, text))
    .catch((e: Error) => notify(`Copying the ${what.toLowerCase()}: ${e.message}`));
}

/** Copy a thread as a link named for its title, which pastes into a composer as a mention of it (T3 Code's copy thread). */
export function copyThreadReference(t: Pick<Thread, "id" | "project" | "title">) {
  copy(threadMention(t.title || "Untitled", threadUrl(window.location.origin, t.project, t.id)), "Thread");
}

/**
 * What the thread menus do (T3 Code's thread actions), and the dialogs they
 * open: render `dialogs` once beside the menu.
 */
export function useThreadActions({ onRename, onFork }: { onRename?(t: Thread): void; onFork?(t: Thread): void } = {}) {
  const qc = useQueryClient();
  const navigate = useNavigate();
  const { threadId } = useParams({ strict: false }) as { threadId?: string };
  const [archiving, setArchiving] = useState<Thread | null>(null);
  const [deleting, setDeleting] = useState<Thread | null>(null);
  const [deleteOpen, setDeleteOpen] = useState(false);
  const [deletingAll, setDeletingAll] = useState<Thread[] | null>(null);
  const [regenerating, setRegenerating] = useState<string | null>(null);

  /** Name the thread again from its first messages (T3 Code's regenerate title). */
  const regenerate = async (t: Thread) => {
    setRegenerating(t.id);
    try {
      const d = await call(api.POST("/v1/threads/{id}/regenerate-title", { params: { path: { id: t.id } } }));
      qc.setQueryData(["thread", t.id], (old: typeof d | undefined) => (old ? { ...old, thread: { ...old.thread, title: d.thread.title } } : d));
      qc.setQueryData(threadsQuery(t.project).queryKey, (list) => list?.map((x) => (x.id === t.id ? { ...x, title: d.thread.title } : x)));
    } catch (e) {
      notify(`Failed to regenerate thread title: ${errorMessage(e)}`);
    } finally {
      setRegenerating(null);
    }
  };

  /** Change your state of each thread, offering to undo it as T3 Code does. */
  const change = async (threads: Thread[], patch: ThreadPatch) => {
    await Promise.all(
      threads.map(async (t) => {
        const before = cached(qc, t);
        try {
          await patchThread(qc, before, patch);
        } catch (e) {
          notify(`Failed to update "${before.title || "Untitled"}": ${errorMessage(e)}`);
          return;
        }
        const action = undoFor(patch, before);
        if (action)
          offerUndo(action, () =>
            patchThread(qc, cached(qc, before), inverse(before, patch)).catch((e) => notify(`Failed to undo: ${errorMessage(e)}`)),
          );
      }),
    );
  };

  const archive = async (t: Thread) => {
    try {
      const d = await call(api.POST("/v1/threads/{id}/archive", { params: { path: { id: t.id } } }));
      qc.setQueryData(["thread", d.thread.id], d);
      void qc.invalidateQueries({ queryKey: ["threads"] });
    } catch (e) {
      notify(`Failed to archive thread: ${errorMessage(e)}`);
    }
  };

  const remove = async (threads: Thread[]) => {
    for (const t of threads) {
      try {
        await call(api.DELETE("/v1/threads/{id}", { params: { path: { id: t.id }, query: { destroy_machines: false } } }));
        qc.setQueryData(threadsQuery(t.project).queryKey, (list) => list?.filter((x) => x.id !== t.id));
        qc.removeQueries({ queryKey: ["thread", t.id] });
        if (t.id === threadId) void navigate({ to: "/projects/$projectId", params: { projectId: t.project }, replace: true });
      } catch (e) {
        notify(`Failed to delete "${t.title || "Untitled"}": ${errorMessage(e)}`);
      }
    }
    void qc.invalidateQueries({ queryKey: ["threads"] });
    void qc.invalidateQueries({ queryKey: ["machines"] });
  };

  /** Do `id` to the threads: one, from its menu, or those selected. */
  const select = async (id: ThreadActionId, threads: Thread[]) => {
    const [t] = threads;
    if (!t) return;
    if (id.startsWith("snooze:")) {
      const preset = id === "snooze:custom" ? null : snoozePresets(new Date()).find((p) => `snooze:${p.id}` === id);
      const until = preset ? preset.until : id === "snooze:custom" ? await requestCustomSnooze() : null;
      if (until) await change(threads, { snoozed_until: until });
      return;
    }
    switch (id) {
      case "find":
        if (t.id !== threadId) void navigate({ to: "/projects/$projectId/threads/$threadId", params: { projectId: t.project, threadId: t.id } });
        requestFind(undefined, t.id);
        return;
      case "pin":
        return change(threads.filter((x) => !x.pinned), { pinned: true });
      case "unpin":
        return change(threads.filter((x) => x.pinned), { pinned: false });
      case "settle":
        return change(threads, { settled: true });
      case "unsettle":
        return change(threads, { settled: false });
      case "wake":
        return change(threads, { snoozed_until: null });
      case "mark-unread":
        return change(threads, { seen: false });
      case "auto-settle:on":
      case "auto-settle:off":
        return change(threads, { auto_settle: id === "auto-settle:on" });
      case "rename":
        onRename?.(t);
        return;
      case "copy-link":
        // In the desktop app, a link that opens it (anastro://projects/…), not its loopback port.
        return copy(threadUrl(desktop ? "anastro:/" : window.location.origin, t.project, t.id), "Thread link");
      case "copy-id":
        return copy(t.id, "Thread ID");
      case "copy-reference":
        return copyThreadReference(t);
      case "regenerate-title":
        return regenerate(t);
      case "fork":
        onFork?.(t);
        return;
      case "add-to-board":
        openAddToBoard(t);
        return;
      case "archive":
        setArchiving(t);
        return;
      case "delete":
        if (threads.length > 1) setDeletingAll(threads);
        else {
          setDeleting(t);
          setDeleteOpen(true);
        }
        return;
    }
  };

  const dialogs = (
    <>
      <ConfirmDialog
        open={!!archiving}
        onOpenChange={(o) => !o && setArchiving(null)}
        title="Archive this thread?"
        description="Its machines are detached and stopped."
        action="Archive"
        onConfirm={() => archiving && void archive(archiving)}
      />
      <ConfirmDialog
        open={!!deletingAll}
        onOpenChange={(o) => !o && setDeletingAll(null)}
        title={`Delete ${deletingAll?.length ?? 0} threads?`}
        description="This permanently clears their conversation history. Their machines are detached and keep running in the project."
        action="Delete"
        onConfirm={() => deletingAll && void remove(deletingAll)}
      />
      {deleting && <DeleteThreadDialog thread={deleting} open={deleteOpen} onOpenChange={setDeleteOpen} />}
    </>
  );

  return { select, change, dialogs, regenerating };
}
