// New board (docs/boards.md §6), from a project's menu or the palette: a
// name and a template, and the new board opens.
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { useEffect, useState } from "react";
import { api, call, errorMessage } from "@/api/client";
import { boardsQuery } from "@/api/queries";
import type { BoardTemplate, Project } from "@/api/types";
import { registerSensitiveStateCleanup } from "@/lib/account-generation";
import { Choice } from "./page";
import { Button } from "./ui/button";
import { Dialog, DialogDescription, DialogFooter, DialogHeader, DialogPanel, DialogPopup, DialogTitle } from "./ui/dialog";
import { Input } from "./ui/input";

const openers = new Set<(project: Project) => void>();
export const openNewBoard = (project: Project) => openers.forEach((open) => open(project));

const TEMPLATES = [
  ["simple", "Backlog, In progress, Review, Done"],
  ["pipeline", "Pipeline: Plan, Build and Review steps"],
] as const;

/** The dialog, mounted once by the shell. */
export function NewBoardHost() {
  const [project, setProject] = useState<Project | null>(null);
  useEffect(() => {
    openers.add(setProject);
    return () => void openers.delete(setProject);
  }, []);
  useEffect(() => registerSensitiveStateCleanup(() => setProject(null)), []);
  return <NewBoardDialog key={project?.id ?? "closed"} project={project} onClose={() => setProject(null)} />;
}

function NewBoardDialog({ project, onClose }: { project: Project | null; onClose(): void }) {
  const qc = useQueryClient();
  const navigate = useNavigate();
  const [name, setName] = useState("");
  const [template, setTemplate] = useState<BoardTemplate>("simple");
  const create = useMutation({
    mutationFn: () =>
      call(api.POST("/v1/projects/{project}/boards", { params: { path: { project: project!.id } }, body: { name: name.trim(), template } })),
    onSuccess: (d) => {
      onClose();
      void qc.invalidateQueries({ queryKey: boardsQuery(d.board.project).queryKey });
      void navigate({ to: "/projects/$projectId/boards/$boardId", params: { projectId: d.board.project, boardId: d.board.id } });
    },
  });
  return (
    <Dialog open={project !== null} onOpenChange={(o) => !o && onClose()}>
      <DialogPopup className="max-w-md">
        <form
          className="contents"
          onSubmit={(e) => {
            e.preventDefault();
            if (name.trim() && project) create.mutate();
          }}
        >
          <DialogHeader>
            <DialogTitle>New board</DialogTitle>
            <DialogDescription>
              Columns everyone in {project?.display_name ?? "the project"} shares. Its cards are threads, or drafts until they start.
            </DialogDescription>
          </DialogHeader>
          <DialogPanel className="flex flex-col gap-3">
            <Input autoFocus aria-label="Board name" placeholder="Release 1.4" value={name} onChange={(e) => setName(e.target.value)} />
            <Choice label="Template" value={template} options={TEMPLATES} onChange={(v) => setTemplate(v as BoardTemplate)} className="w-full" />
            {create.isError && <p className="text-xs text-destructive-foreground">{errorMessage(create.error)}</p>}
          </DialogPanel>
          <DialogFooter>
            <Button type="button" variant="ghost" onClick={onClose}>
              Cancel
            </Button>
            <Button type="submit" disabled={!name.trim() || !project || create.isPending}>
              Create board
            </Button>
          </DialogFooter>
        </form>
      </DialogPopup>
    </Dialog>
  );
}
