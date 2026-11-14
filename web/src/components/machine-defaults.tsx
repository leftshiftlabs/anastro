import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { api, call } from "@/api/client";
import type { components } from "@/api/cluster";
import { Choice } from "./page";
import { Field } from "./settings-layout";
import { ErrorOrStepUp } from "./step-up";
import { Button } from "./ui/button";
import { Dialog, DialogPopup, DialogHeader, DialogTitle, DialogDescription, DialogPanel, DialogFooter } from "./ui/dialog";
import { Input } from "./ui/input";

type Defaults = components["schemas"]["MachineDefaults"];

export function MachineDefaults({ project }: { project: { id: string; display_name: string } }) {
  const [open, setOpen] = useState(false);
  const query = useQuery({
    queryKey: ["machine-defaults", project.id],
    enabled: open,
    queryFn: () => call(api.GET("/v1/projects/{project}/machine-defaults", { params: { path: { project: project.id } } })),
  });
  return (
    <>
      <Button size="sm" variant="outline" onClick={() => setOpen(true)}>Machine defaults</Button>
      <Dialog open={open} onOpenChange={setOpen}>
        <DialogPopup>
          <DialogHeader>
            <DialogTitle>Machine defaults for {project.display_name}</DialogTitle>
            <DialogDescription>New machines inherit these values unless their creator overrides them. Project owners can change them.</DialogDescription>
          </DialogHeader>
          {query.data && <DefaultsForm key={project.id} project={project.id} initial={query.data} close={() => setOpen(false)} />}
          {query.error && <DialogPanel><ErrorOrStepUp error={query.error} retry={() => void query.refetch()} /></DialogPanel>}
        </DialogPopup>
      </Dialog>
    </>
  );
}

function DefaultsForm({ project, initial, close }: { project: string; initial: Defaults; close(): void }) {
  const qc = useQueryClient();
  const [env, setEnv] = useState<string>(initial.environment?.kind ?? "inherit");
  const [flake, setFlake] = useState(initial.environment?.kind === "nix" ? initial.environment.flake : "");
  const [caps, setCaps] = useState((initial.capabilities ?? []).join(", "));
  const save = useMutation({
    mutationFn: () => call(api.PUT("/v1/projects/{project}/machine-defaults", {
      params: { path: { project } },
      body: {
        environment: env === "inherit" ? null : env === "nix" ? { kind: "nix", flake } : env === "macos" ? { kind: "macos" } : { kind: "base" },
        capabilities: caps.split(",").map(c => c.trim()).filter(Boolean),
      },
    })),
    onSuccess: (data) => {
      qc.setQueryData(["machine-defaults", project], data);
      close();
    },
  });
  return (
    <form onSubmit={e => { e.preventDefault(); save.mutate(); }}>
      <DialogPanel className="space-y-4">
        <Field label="Default environment">
          <Choice label="Default environment" value={env} onChange={setEnv} options={[
            ["inherit", "Cluster default"], ["base", "Linux base image"], ["nix", "Nix guest image"], ["macos", "macOS (Tart)"],
          ]} />
        </Field>
        {env === "nix" && <Field label="Flake"><Input aria-label="Default flake" value={flake} onChange={e => setFlake(e.target.value)} required /></Field>}
        <Field label="Required capabilities" hint="Comma-separated worker capabilities, such as xcode, gpu:cuda or usb:lab.">
          <Input aria-label="Default capabilities" value={caps} onChange={e => setCaps(e.target.value)} />
        </Field>
        {save.error && <ErrorOrStepUp error={save.error} retry={() => save.mutate()} />}
      </DialogPanel>
      <DialogFooter><Button type="submit" disabled={save.isPending}>Save defaults</Button></DialogFooter>
    </form>
  );
}
