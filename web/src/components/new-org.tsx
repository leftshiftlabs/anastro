// New org, from the sidebar's org menu, Settings and the palette (§18.8): a
// name, and you're switched into it as its owner.
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { useEffect, useState } from "react";
import { api, call, errorMessage } from "@/api/client";
import { orgsQuery } from "@/api/queries";
import { registerSensitiveStateCleanup } from "@/lib/account-generation";
import { useUi } from "@/lib/store";
import { Button } from "./ui/button";
import { Dialog, DialogDescription, DialogFooter, DialogHeader, DialogPanel, DialogPopup, DialogTitle } from "./ui/dialog";
import { Input } from "./ui/input";

const openers = new Set<() => void>();
export const openNewOrg = () => openers.forEach((open) => open());

/** What the API takes: lowercase letters, digits and dashes. */
export const orgSlug = (s: string) =>
  s
    .toLowerCase()
    .replace(/[^a-z0-9-]+/g, "-")
    .replace(/-+/g, "-")
    .replace(/^-/, "");

/** The dialog, mounted once by the shell. */
export function NewOrgHost() {
  const [open, setOpen] = useState(false);
  useEffect(() => {
    const show = () => setOpen(true);
    openers.add(show);
    return () => void openers.delete(show);
  }, []);
  return <NewOrgDialog open={open} onOpenChange={setOpen} />;
}

function NewOrgDialog({ open, onOpenChange }: { open: boolean; onOpenChange(open: boolean): void }) {
  const qc = useQueryClient();
  const navigate = useNavigate();
  const setOrg = useUi((s) => s.setOrg);
  const [name, setName] = useState("");
  const slug = name.replace(/-+$/, "");
  const create = useMutation({
    mutationFn: (name: string) => call(api.POST("/v1/orgs", { body: { name } })),
    onSuccess: async (org) => {
      onOpenChange(false);
      setName("");
      await qc.invalidateQueries({ queryKey: orgsQuery.queryKey });
      // Leave the old org's project first, or the URL would pick its org again.
      await navigate({ to: "/" });
      setOrg(org.id);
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
    <Dialog
      open={open}
      onOpenChange={(o) => {
        onOpenChange(o);
        if (!o) create.reset();
      }}
    >
      <DialogPopup className="max-w-md">
        <form
          onSubmit={(e) => {
            e.preventDefault();
            if (slug) create.mutate(slug);
          }}
        >
          <DialogHeader>
            <DialogTitle>New org</DialogTitle>
            <DialogDescription>
              An org shares projects, the GitHub App's installations, inference accounts and secrets with the people you invite. You own it.
            </DialogDescription>
          </DialogHeader>
          <DialogPanel>
            <Input
              autoFocus
              aria-label="Org name"
              placeholder="acme"
              className="font-mono"
              value={name}
              onChange={(e) => {
                setName(orgSlug(e.target.value));
                create.reset();
              }}
            />
            <p className="mt-2 text-xs text-muted-foreground">Lowercase letters, digits and dashes, unique on this cluster.</p>
            {create.isError && <p className="mt-2 text-xs text-destructive-foreground">{errorMessage(create.error)}</p>}
          </DialogPanel>
          <DialogFooter>
            <Button type="button" variant="ghost" onClick={() => onOpenChange(false)}>
              Cancel
            </Button>
            <Button type="submit" disabled={!slug || create.isPending}>
              Create org
            </Button>
          </DialogFooter>
        </form>
      </DialogPopup>
    </Dialog>
  );
}
