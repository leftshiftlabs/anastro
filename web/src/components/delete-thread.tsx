import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useNavigate, useParams } from "@tanstack/react-router";
import { useState } from "react";
import { api, call, errorMessage } from "@/api/client";
import { machinesQuery, threadsQuery } from "@/api/queries";
import type { Thread } from "@/api/types";
import { notify } from "./notices";
import { Button } from "./ui/button";
import { Dialog, DialogDescription, DialogFooter, DialogHeader, DialogPanel, DialogPopup, DialogTitle } from "./ui/dialog";
import { Switch } from "./ui/switch";

/**
 * Delete a thread (§14.12), as T3 Code confirms it, and offer to destroy its
 * machines as T3 Code offers to remove a worktree; otherwise they're detached
 * and keep running. Deleting the thread you're on goes to the project's next
 * thread, or the project.
 */
export function DeleteThreadDialog({
  thread: t,
  open,
  onOpenChange,
  sideChat = false,
  onDeleted,
}: {
  thread: Pick<Thread, "id" | "project" | "title">;
  open: boolean;
  onOpenChange(open: boolean): void;
  /** A side chat's (§14.14), as T3 Code words it. */
  sideChat?: boolean;
  onDeleted?(): void;
}) {
  const qc = useQueryClient();
  const navigate = useNavigate();
  const { threadId } = useParams({ strict: false }) as { threadId?: string };
  const machines = useQuery({ ...machinesQuery({ thread: t.id }), enabled: open });
  const attached = (machines.data ?? []).filter((m) => m.state !== "destroyed" && m.desired_state !== "destroyed");
  const [destroy, setDestroy] = useState(false);
  const remove = useMutation({
    mutationFn: (destroy_machines: boolean) =>
      call(api.DELETE("/v1/threads/{id}", { params: { path: { id: t.id }, query: { destroy_machines } } })),
    onSuccess: () => {
      const next = qc.getQueryData(threadsQuery(t.project).queryKey)?.find((x) => x.id !== t.id);
      qc.setQueryData(threadsQuery(t.project).queryKey, (list) => list?.filter((x) => x.id !== t.id));
      void qc.invalidateQueries({ queryKey: ["threads"] });
      void qc.invalidateQueries({ queryKey: ["machines"] });
      if (threadId === t.id) {
        void (next
          ? navigate({ to: "/projects/$projectId/threads/$threadId", params: { projectId: t.project, threadId: next.id }, replace: true })
          : navigate({ to: "/projects/$projectId", params: { projectId: t.project }, replace: true }));
      }
      qc.removeQueries({ queryKey: ["thread", t.id] });
      onDeleted?.();
    },
    onError: (e) => notify(`Failed to delete thread: ${errorMessage(e)}`),
  });
  const names = attached.map((m) => m.name).join(", ");
  return (
    <Dialog
      open={open}
      onOpenChange={(o) => {
        if (!o) setDestroy(false);
        onOpenChange(o);
      }}
    >
      <DialogPopup showCloseButton={false} className="max-w-md">
        <DialogHeader>
          <DialogTitle>
            Delete {sideChat ? "side chat" : "thread"} "{t.title || "Untitled"}"?
          </DialogTitle>
          <DialogDescription>
            {sideChat ? "This permanently clears its conversation history." : "This permanently clears conversation history for this thread."}
            {attached.length > 0 && !destroy && ` Its machines (${names}) are detached and keep running in the project.`}
          </DialogDescription>
        </DialogHeader>
        {attached.length > 0 && (
          <DialogPanel>
            <label className="flex items-center justify-between gap-4 rounded-lg border px-3 py-2.5">
              <span>
                <span className="block text-sm font-medium">Destroy its machines too</span>
                <span className="block text-xs text-muted-foreground">{names}: their files are kept only in their snapshots.</span>
              </span>
              <Switch aria-label="Destroy its machines too" checked={destroy} onCheckedChange={setDestroy} />
            </label>
          </DialogPanel>
        )}
        <DialogFooter>
          <Button variant="ghost" onClick={() => onOpenChange(false)}>
            Cancel
          </Button>
          <Button
            variant="destructive"
            onClick={() => {
              onOpenChange(false);
              remove.mutate(destroy);
              setDestroy(false);
            }}
          >
            Delete
          </Button>
        </DialogFooter>
      </DialogPopup>
    </Dialog>
  );
}
