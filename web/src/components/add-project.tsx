// Add project, from the no-projects hero, the Welcome page or the palette
// (T3 Code's add-project command): a name, and the new project opens.
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { useEffect, useState } from "react";
import { api, call, errorMessage } from "@/api/client";
import { registerSensitiveStateCleanup } from "@/lib/account-generation";
import { slug } from "@/lib/format";
import { useCurrent } from "@/lib/org";
import { Button } from "./ui/button";
import { Dialog, DialogDescription, DialogFooter, DialogHeader, DialogPanel, DialogPopup, DialogTitle } from "./ui/dialog";
import { Input } from "./ui/input";

const openers = new Set<() => void>();
export const openAddProject = () => openers.forEach((open) => open());

/** The dialog, mounted once by the shell. */
export function AddProjectHost() {
  const [open, setOpen] = useState(false);
  useEffect(() => {
    const show = () => setOpen(true);
    openers.add(show);
    return () => void openers.delete(show);
  }, []);
  return <AddProjectDialog open={open} onOpenChange={setOpen} />;
}

function AddProjectDialog({ open, onOpenChange }: { open: boolean; onOpenChange(open: boolean): void }) {
  const { org } = useCurrent();
  const qc = useQueryClient();
  const navigate = useNavigate();
  const [name, setName] = useState("");
  const id = slug(name);
  const create = useMutation({
    mutationFn: (display: string) => call(api.POST("/v1/projects", { body: { org: org!.id, name: slug(display), display_name: display } })),
    onSuccess: (p) => {
      onOpenChange(false);
      setName("");
      void qc.invalidateQueries({ queryKey: ["projects"] });
      void navigate({ to: "/projects/$projectId", params: { projectId: p.id } });
    },
  });
  const resetCreate = create.reset;
  useEffect(
    () =>
      registerSensitiveStateCleanup(() => {
        onOpenChange(false);
        setName("");
        resetCreate();
      }),
    [onOpenChange, resetCreate],
  );
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogPopup className="max-w-md">
        <form
          onSubmit={(e) => {
            e.preventDefault();
            if (id && org) create.mutate(name.trim());
          }}
        >
          <DialogHeader>
            <DialogTitle>Add project</DialogTitle>
            <DialogDescription>A project holds threads and the machines they make{org ? `, in ${org.name}` : ""}.</DialogDescription>
          </DialogHeader>
          <DialogPanel>
            <Input autoFocus aria-label="Project name" placeholder="My project" value={name} onChange={(e) => setName(e.target.value)} />
            {id && id !== name.trim() && (
              <p className="mt-2 text-xs text-muted-foreground">
                ID <span className="font-mono">{id}</span>
              </p>
            )}
            {create.isError && <p className="mt-2 text-xs text-destructive-foreground">{errorMessage(create.error)}</p>}
          </DialogPanel>
          <DialogFooter>
            <Button type="button" variant="ghost" onClick={() => onOpenChange(false)}>
              Cancel
            </Button>
            <Button type="submit" disabled={!id || !org || create.isPending}>
              Add project
            </Button>
          </DialogFooter>
        </form>
      </DialogPopup>
    </Dialog>
  );
}
