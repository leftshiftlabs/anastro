import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Server } from "lucide-react";
import { useState } from "react";
import { api, call, errorMessage } from "@/api/client";
import { macWorkersQuery } from "@/api/queries";
import type { components } from "@/api/cluster";
import { Choice } from "./page";
import { Field, SettingsEmpty, SettingsLoading, SettingsSection } from "./settings-layout";
import { ErrorAlert } from "./error-alert";
import { Button } from "./ui/button";
import { Input } from "./ui/input";

type Defaults = components["schemas"]["MachineDefaults"];

/** A project's machine defaults (§2.3): what new machines inherit unless their creator overrides them. */
export function MachineDefaults({ project, canEdit }: { project: string; canEdit: boolean }) {
  const query = useQuery({
    queryKey: ["machine-defaults", project],
    queryFn: () => call(api.GET("/v1/projects/{project}/machine-defaults", { params: { path: { project } } })),
  });
  return (
    <SettingsSection
      title="Machine defaults"
      icon={<Server className="size-4 text-muted-foreground" />}
      description={`New machines inherit these unless their creator overrides them.${canEdit ? "" : " The project's owners change them."}`}
    >
      {query.isPending ? (
        <SettingsLoading rows={1} />
      ) : query.isError ? (
        <SettingsEmpty>{errorMessage(query.error)}</SettingsEmpty>
      ) : (
        <DefaultsForm key={project} project={project} initial={query.data} disabled={!canEdit} />
      )}
    </SettingsSection>
  );
}

function DefaultsForm({ project, initial, disabled }: { project: string; initial: Defaults; disabled: boolean }) {
  const qc = useQueryClient();
  const [env, setEnv] = useState<string>(initial.environment?.kind ?? "inherit");
  const [flake, setFlake] = useState(initial.environment?.kind === "nix" ? initial.environment.flake : "");
  const [caps, setCaps] = useState((initial.capabilities ?? []).join(", "));
  const macWorkers = useQuery(macWorkersQuery).data;
  const save = useMutation({
    mutationFn: () => call(api.PUT("/v1/projects/{project}/machine-defaults", {
      params: { path: { project } },
      body: {
        environment: env === "inherit" ? null : env === "nix" ? { kind: "nix", flake } : env === "macos" ? { kind: "macos" } : { kind: "base" },
        capabilities: caps.split(",").map(c => c.trim()).filter(Boolean),
      },
    })),
    onSuccess: (data) => qc.setQueryData(["machine-defaults", project], data),
  });
  return (
    <form className="space-y-4 px-4 py-3" onSubmit={e => { e.preventDefault(); save.mutate(); }}>
      <Field label="Default environment">
        <Choice label="Default environment" value={env} onChange={setEnv} disabled={disabled} options={[
          ["inherit", "Cluster default"], ["base", "Linux base image"], ["nix", "Nix guest image"],
          ...(macWorkers || env === "macos" ? [["macos", "macOS (Tart)"] as [string, string]] : []),
        ]} />
      </Field>
      {env === "nix" && <Field label="Flake"><Input aria-label="Default flake" value={flake} disabled={disabled} onChange={e => setFlake(e.target.value)} required /></Field>}
      <Field label="Required capabilities" hint="Comma-separated worker capabilities, such as xcode, gpu:cuda or usb:lab.">
        <Input aria-label="Default capabilities" value={caps} disabled={disabled} onChange={e => setCaps(e.target.value)} />
      </Field>
      {save.error && <ErrorAlert error={save.error} />}
      {!disabled && (
        <div className="flex justify-end">
          <Button size="sm" type="submit" disabled={save.isPending}>Save defaults</Button>
        </div>
      )}
    </form>
  );
}
