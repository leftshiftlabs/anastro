// A card's gate (docs/board-automation.md §5), where people decide it
// outside the board: the thread's header, when its card waits on you.
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { CheckIcon, MessageSquareWarningIcon, ShieldCheckIcon } from "lucide-react";
import { useState } from "react";
import { api, call, errorMessage } from "@/api/client";
import type { Card, Project } from "@/api/types";
import { reviewLabel } from "@/lib/board";
import { notify } from "./notices";
import { Button } from "./ui/button";
import { Dialog, DialogDescription, DialogFooter, DialogHeader, DialogPanel, DialogPopup, DialogTitle } from "./ui/dialog";
import { Textarea } from "./ui/textarea";

export const threadCardsQuery = (thread: string) => ({
  queryKey: ["thread", thread, "cards"] as const,
  queryFn: () => call(api.GET("/v1/threads/{id}/cards", { params: { path: { id: thread } } })),
});

/** Approve or Request changes, for the thread's card that waits on you. */
export function CardGate({ thread, project }: { thread: string; project: Project | undefined }) {
  const qc = useQueryClient();
  const cards = useQuery({ ...threadCardsQuery(thread), enabled: !!project?.boards }).data ?? [];
  const waiting = cards.find((c) => c.card.review?.can_decide);
  const [asking, setAsking] = useState<Card | null>(null);
  const review = useMutation({
    mutationFn: ({ decision, comment }: { decision: "approve" | "request_changes"; comment?: string }) =>
      call(
        api.POST("/v1/projects/{project}/boards/{board}/cards/{card}/review", {
          params: { path: { project: project!.id, board: waiting!.board, card: waiting!.card.id } },
          body: { decision, comment: comment ?? "" },
        }),
      ),
    onSuccess: () => setAsking(null),
    onError: (e) => notify(`Failed to review the card: ${errorMessage(e)}`),
    onSettled: () => {
      void qc.invalidateQueries({ queryKey: ["thread", thread, "cards"] });
      void qc.invalidateQueries({ queryKey: ["boards", project?.id] });
    },
  });
  if (!waiting?.card.review) return null;
  return (
    <div role="group" aria-label={`Review at ${waiting.column_name}`} className="flex shrink-0 items-center gap-1">
      <span className="flex items-center gap-1 text-xs text-muted-foreground max-sm:hidden" title={`${waiting.board_name}: ${waiting.column_name}`}>
        <ShieldCheckIcon className="size-3" />
        {reviewLabel(waiting.card.review)}
      </span>
      <Button size="xs" variant="outline" disabled={review.isPending} onClick={() => review.mutate({ decision: "approve" })}>
        <CheckIcon /> Approve
      </Button>
      <Button size="xs" variant="ghost" disabled={review.isPending} onClick={() => setAsking(waiting.card)}>
        <MessageSquareWarningIcon /> Request changes
      </Button>
      <ChangesDialog
        key={asking?.id ?? "none"}
        card={asking}
        pending={review.isPending}
        onClose={() => setAsking(null)}
        onSend={(comment) => review.mutate({ decision: "request_changes", comment })}
      />
    </div>
  );
}

export function ChangesDialog({ card, pending, onClose, onSend }: { card: Card | null; pending: boolean; onClose(): void; onSend(comment: string): void }) {
  const [comment, setComment] = useState("");
  return (
    <Dialog open={card !== null} onOpenChange={(o) => !o && onClose()}>
      <DialogPopup className="max-w-md">
        <form
          className="contents"
          onSubmit={(e) => {
            e.preventDefault();
            if (comment.trim()) onSend(comment.trim());
          }}
        >
          <DialogHeader>
            <DialogTitle>Request changes</DialogTitle>
            <DialogDescription>Sent to "{card?.title}"'s thread, and its column's step runs again.</DialogDescription>
          </DialogHeader>
          <DialogPanel>
            <Textarea autoFocus aria-label="What should change" rows={5} value={comment} onChange={(e) => setComment(e.target.value)} />
          </DialogPanel>
          <DialogFooter>
            <Button type="button" variant="ghost" onClick={onClose}>
              Cancel
            </Button>
            <Button type="submit" disabled={!comment.trim() || pending}>
              Request changes
            </Button>
          </DialogFooter>
        </form>
      </DialogPopup>
    </Dialog>
  );
}

