// Add to board (docs/boards.md §6), from a thread's menu: one of its
// project's boards and a column there; the column's step runs.
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useEffect, useState } from "react";
import { api, call, errorMessage } from "@/api/client";
import { boardsQuery } from "@/api/queries";
import type { Thread } from "@/api/types";
import { registerSensitiveStateCleanup } from "@/lib/account-generation";
import { startsOnEntry } from "@/lib/board";
import { notify } from "./notices";
import { openNewBoard } from "./new-board";
import { Choice } from "./page";
import { Button } from "./ui/button";
import { Dialog, DialogDescription, DialogFooter, DialogHeader, DialogPanel, DialogPopup, DialogTitle } from "./ui/dialog";

const openers = new Set<(thread: Thread) => void>();
export const openAddToBoard = (thread: Thread) => openers.forEach((open) => open(thread));

/** The dialog, mounted once by the shell. */
export function AddToBoardHost() {
  const [thread, setThread] = useState<Thread | null>(null);
  useEffect(() => {
    openers.add(setThread);
    return () => void openers.delete(setThread);
  }, []);
  useEffect(() => registerSensitiveStateCleanup(() => setThread(null)), []);
  return thread ? <AddToBoardDialog key={thread.id} thread={thread} onClose={() => setThread(null)} /> : null;
}

function AddToBoardDialog({ thread, onClose }: { thread: Thread; onClose(): void }) {
  const qc = useQueryClient();
  const boards = useQuery(boardsQuery(thread.project));
  const list = boards.data ?? [];
  const [board, setBoard] = useState<string | null>(null);
  const [column, setColumn] = useState<string | null>(null);
  const chosen = list.find((b) => b.id === board) ?? list[0];
  const columns = chosen ? [...chosen.columns].sort((a, b) => a.position - b.position) : [];
  const into = columns.find((c) => c.id === column) ?? columns[0];
  const add = useMutation({
    mutationFn: () =>
      call(
        api.POST("/v1/projects/{project}/boards/{board}/cards", {
          params: { path: { project: thread.project, board: chosen!.id } },
          body: { thread: thread.id, column: into?.id },
        }),
      ),
    onSuccess: (r) => {
      if (r.step_error) notify(`Added, but the column's step wasn't sent: ${r.step_error}`);
      else notify(`Added to ${chosen!.name}`);
      void qc.invalidateQueries({ queryKey: ["boards", thread.project] });
      onClose();
    },
  });
  return (
    <Dialog open onOpenChange={(o) => !o && onClose()}>
      <DialogPopup className="max-w-md">
        <form
          className="contents"
          onSubmit={(e) => {
            e.preventDefault();
            if (chosen) add.mutate();
          }}
        >
          <DialogHeader>
            <DialogTitle>Add to board</DialogTitle>
            <DialogDescription>
              {startsOnEntry(into) ? `"${into?.name}" starts an agent turn.` : "The thread goes on the board as a card, as it is."}
            </DialogDescription>
          </DialogHeader>
          <DialogPanel className="flex flex-col gap-3">
            {boards.isSuccess && list.length === 0 ? (
              <p className="text-sm text-muted-foreground">The project has no boards yet.</p>
            ) : (
              <>
                <Choice
                  label="Board"
                  value={chosen?.id ?? ""}
                  options={list.map((b) => [b.id, b.name] as const)}
                  onChange={(v) => {
                    setBoard(v);
                    setColumn(null);
                  }}
                  className="w-full"
                />
                {columns.length > 0 && (
                  <Choice label="Column" value={into?.id ?? ""} options={columns.map((c) => [c.id, c.name] as const)} onChange={setColumn} className="w-full" />
                )}
              </>
            )}
            {add.isError && <p className="text-xs text-destructive-foreground">{errorMessage(add.error)}</p>}
          </DialogPanel>
          <DialogFooter>
            <Button type="button" variant="ghost" onClick={onClose}>
              Cancel
            </Button>
            {boards.isSuccess && list.length === 0 ? (
              <Button
                type="button"
                onClick={() => {
                  const project = qc.getQueryData<{ id: string }[]>(["projects"])?.find((p) => p.id === thread.project);
                  onClose();
                  if (project) openNewBoard(project as Parameters<typeof openNewBoard>[0]);
                }}
              >
                New board
              </Button>
            ) : (
              <Button type="submit" disabled={!chosen || add.isPending}>
                Add to board
              </Button>
            )}
          </DialogFooter>
        </form>
      </DialogPopup>
    </Dialog>
  );
}
