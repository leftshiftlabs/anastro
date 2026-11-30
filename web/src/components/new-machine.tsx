import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { CircleCheck, Plus, X } from "lucide-react";
import { useState } from "react";
import { api, call } from "@/api/client";
import { machineQuery, macWorkersQuery, threadsQuery } from "@/api/queries";
import type { CreateMachine, Machine, Project } from "@/api/types";
import { explainPlacement } from "@/lib/placement";
import { useUi } from "@/lib/store";
import { Choice } from "./page";
import { PlacementNotice } from "./placement";
import { Field } from "./settings-layout";
import { ErrorAlert } from "./error-alert";
import { MachineDot, machineState } from "./state";
import { Button } from "./ui/button";
import { Dialog, DialogDescription, DialogFooter, DialogHeader, DialogPanel, DialogPopup, DialogTitle } from "./ui/dialog";
import { Input } from "./ui/input";
import { Spinner } from "./ui/spinner";
import { Switch } from "./ui/switch";
import { ToggleGroup, ToggleGroupItem } from "./ui/toggle-group";

const GIB = 2 ** 30;

/** `CreateMachine`'s defaults (§14.8). */
export const defaults = { cpus: 2, memoryGib: 4, diskGib: 20 };

const TRUSTED = "controlplane:trusted-only";

type Var = { key: string; value: string };

const validName = (n: string) => /^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$/.test(n);
const validVar = (k: string) => /^[A-Za-z_][A-Za-z0-9_]*$/.test(k);

/** A machine outside any thread (§14.8): its resources, environment, variables and where it starts from. */
export function NewMachine({ projects, project: initial }: { projects: Project[]; project?: Project }) {
  const [open, setOpen] = useState(false);
  return (
    <>
      <Button size="sm" onClick={() => setOpen(true)} disabled={projects.length === 0}>
        <Plus /> New machine
      </Button>
      <Dialog open={open} onOpenChange={setOpen}>
        <DialogPopup className="max-w-xl">
          {open && <Form projects={projects} initial={initial ?? projects[0]} onClose={() => setOpen(false)} />}
        </DialogPopup>
      </Dialog>
    </>
  );
}

function Form({ projects, initial, onClose }: { projects: Project[]; initial?: Project; onClose(): void }) {
  const qc = useQueryClient();
  const [project, setProject] = useState(initial?.id ?? "");
  const [name, setName] = useState("");
  const [customCpus, setCpus] = useState<string>();
  const [customMemory, setMemory] = useState<string>();
  const [customDisk, setDisk] = useState<string>();
  const [env, setEnv] = useState<"project" | "base" | "nix" | "macos">("project");
  const [capabilities, setCapabilities] = useState("");
  const [inheritCapabilities, setInheritCapabilities] = useState(true);
  const [flake, setFlake] = useState("");
  const [vars, setVars] = useState<Var[]>([]);
  const [from, setFrom] = useState("");
  const [trusted, setTrusted] = useState(false);
  const [thread, setThread] = useState("*");
  const [made, setMade] = useState<Machine>();
  const threads = useQuery({ ...threadsQuery(project), enabled: !!project });

  const projectDefaults = useQuery({
    queryKey: ["machine-defaults", project],
    enabled: !!project,
    queryFn: () => call(api.GET("/v1/projects/{project}/machine-defaults", { params: { path: { project } } })),
  });
  const macWorkers = useQuery(macWorkersQuery).data;
  const macos = env === "macos" || (env === "project" && projectDefaults.data?.environment?.kind === "macos");
  const preset = macos ? { cpus: 4, memoryGib: 8, diskGib: 64 } : defaults;
  const cpus = customCpus ?? String(preset.cpus);
  const memory = customMemory ?? String(preset.memoryGib);
  const disk = customDisk ?? String(preset.diskGib);
  const problems: string[] = [];
  if (name && !validName(name)) problems.push("The name takes 1-63 lowercase letters, digits and dashes, not starting or ending with a dash.");
  const n = (s: string) => Number(s);
  if (!Number.isInteger(n(cpus)) || n(cpus) < 1 || n(cpus) > 256) problems.push("CPUs: a whole number from 1 to 256.");
  if (!(n(memory) >= 0.25)) problems.push("Memory: at least 0.25 GiB.");
  if (!(n(disk) >= 1)) problems.push("Disk: at least 1 GiB.");
  if (macos && (n(cpus) < 4 || n(memory) < 4 || n(disk) < 64)) problems.push("macOS needs at least 4 CPUs, 4 GiB memory and a 64 GiB disk.");
  if (env === "nix" && !flake.trim()) problems.push("A Nix environment needs a flake reference.");
  const keys = vars.map((v) => v.key.trim()).filter(Boolean);
  if (keys.some((k) => !validVar(k))) problems.push("Variable names take letters, digits and underscores, not starting with a digit.");
  if (new Set(keys).size !== keys.length) problems.push("Each variable once.");

  const body = (): CreateMachine => ({
    project,
    ...(name.trim() ? { name: name.trim() } : {}),
    ...(customCpus !== undefined ? { cpus: n(cpus) } : {}),
    ...(customMemory !== undefined ? { memory_bytes: Math.round(n(memory) * GIB) } : {}),
    ...(customDisk !== undefined ? { disk_bytes: Math.round(n(disk) * GIB) } : {}),
    ...(env === "nix" ? { environment: { kind: "nix", flake: flake.trim() } } : env === "macos" ? { environment: { kind: "macos" } } : env === "base" ? { environment: { kind: "base" } } : {}),
    ...(!inheritCapabilities ? { capabilities: capabilities.split(",").map(c => c.trim()).filter(Boolean) } : {}),
    ...(keys.length ? { env: Object.fromEntries(vars.filter((v) => v.key.trim()).map((v) => [v.key.trim(), v.value])) } : {}),
    ...(from.trim() ? { from: from.trim() } : {}),
    ...(trusted ? { tolerations: [TRUSTED] } : {}),
    ...(thread !== "*" ? { thread } : {}),
  });
  const create = useMutation({
    mutationFn: () => call(api.POST("/v1/machines", { body: body() })),
    onSuccess: (m) => {
      qc.setQueryData(machineQuery(m.id).queryKey, m);
      void qc.invalidateQueries({ queryKey: ["machines"] });
      setMade(m);
    },
  });

  if (made) return <Placing machine={made} onClose={onClose} />;
  return (
    <form
      className="flex min-h-0 flex-col"
      onSubmit={(e) => {
        e.preventDefault();
        if (problems.length === 0) create.mutate();
      }}
    >
      <DialogHeader>
        <DialogTitle>New machine</DialogTitle>
        <DialogDescription>A sandbox with its own workspace, outside any thread unless you attach it to one.</DialogDescription>
      </DialogHeader>
      <DialogPanel className="space-y-5">
        <div className="grid grid-cols-2 gap-3">
          <Field label="Project">
            <Choice
              label="Project"
              className="w-full"
              value={project}
              onChange={(p) => {
                setProject(p);
                setThread("*");
              }}
              options={projects.map((p) => [p.id, p.display_name] as const)}
            />
          </Field>
          <Field label="Name" hint="Optional: one is made up.">
            <Input aria-label="Name" font="mono" placeholder="auth-repro" value={name} onChange={(e) => setName(e.target.value)} />
          </Field>
        </div>

        <fieldset className="space-y-2">
          <legend className="text-xs font-medium">Resources</legend>
          <div className="grid grid-cols-3 gap-3">
            <Field label="CPUs" hint={`Default ${preset.cpus}`}>
              <Input aria-label="CPUs" type="number" min={1} max={256} value={cpus} onChange={(e) => setCpus(e.target.value)} />
            </Field>
            <Field label="Memory (GiB)" hint={`Default ${preset.memoryGib}`}>
              <Input aria-label="Memory (GiB)" type="number" min={0.25} step={0.25} value={memory} onChange={(e) => setMemory(e.target.value)} />
            </Field>
            <Field label="Disk (GiB)" hint={`Default ${preset.diskGib}`}>
              <Input aria-label="Disk (GiB)" type="number" min={1} value={disk} onChange={(e) => setDisk(e.target.value)} />
            </Field>
          </div>
        </fieldset>

        <fieldset className="space-y-2">
          <legend className="text-xs font-medium">Environment</legend>
          <ToggleGroup
            aria-label="Environment"
            value={[env]}
            onValueChange={(v) => v[0] && setEnv(v[0] as typeof env)}
            className="w-fit"
          >
            <ToggleGroupItem value="project">Project default</ToggleGroupItem>
            {macWorkers && <ToggleGroupItem value="macos">macOS</ToggleGroupItem>}
            <ToggleGroupItem value="base">Base image</ToggleGroupItem>
            <ToggleGroupItem value="nix">Nix flake</ToggleGroupItem>
          </ToggleGroup>
          {env !== "nix" ? (
            <p className="text-xs text-muted-foreground">{env === "macos" ? "A dedicated Tart VM on an Apple Silicon worker." : env === "project" ? "Use this project's machine environment default." : "The Linux guest image shipped with Anastro."}</p>
          ) : (
            <Field label="Flake" hint="A flake output that builds a guest environment, fetched from the cluster's binary caches.">
              <Input
                aria-label="Flake"
                font="mono"
                placeholder="github:acme/envs#node"
                value={flake}
                onChange={(e) => setFlake(e.target.value)}
              />
            </Field>
          )}
        </fieldset>

        <Field label="Worker capabilities" hint="Inherit project defaults, or specify comma-separated capabilities.">
          <label className="flex items-center gap-2 text-xs"><Switch checked={inheritCapabilities} onCheckedChange={setInheritCapabilities} />Use project capabilities</label>
          {!inheritCapabilities && <Input aria-label="Capabilities" value={capabilities} onChange={e => setCapabilities(e.target.value)} placeholder="xcode, gpu:cuda, usb:lab" />}
        </Field>

        <fieldset className="space-y-2">
          <div className="flex items-center justify-between">
            <legend className="text-xs font-medium">Environment variables</legend>
            <Button size="xs" variant="ghost" onClick={() => setVars([...vars, { key: "", value: "" }])}>
              <Plus /> Add variable
            </Button>
          </div>
          {vars.length === 0 ? (
            <p className="text-xs text-muted-foreground">None. Every command and terminal in it gets these.</p>
          ) : (
            <div className="space-y-2">
              {vars.map((v, i) => (
                <div key={i} className="flex items-center gap-2">
                  <Input
                    aria-label={`Variable ${i + 1} name`}
                    font="mono"
                    size="sm"
                    placeholder="NAME"
                    className="w-2/5"
                    value={v.key}
                    onChange={(e) => setVars(vars.map((x, j) => (j === i ? { ...x, key: e.target.value } : x)))}
                  />
                  <Input
                    aria-label={`Variable ${i + 1} value`}
                    font="mono"
                    size="sm"
                    placeholder="value"
                    value={v.value}
                    onChange={(e) => setVars(vars.map((x, j) => (j === i ? { ...x, value: e.target.value } : x)))}
                  />
                  <Button
                    size="icon-xs"
                    variant="ghost"
                    aria-label={`Remove variable ${i + 1}`}
                    onClick={() => setVars(vars.filter((_, j) => j !== i))}
                  >
                    <X />
                  </Button>
                </div>
              ))}
              <p className="text-xs text-muted-foreground">Not for secrets: they're stored with the machine. Bind secrets to the project instead.</p>
            </div>
          )}
        </fieldset>

        <div className="grid grid-cols-2 gap-3">
          <Field label="From a snapshot" hint="Optional: an fs_id from a machine's history. Default: an empty workspace.">
            <Input aria-label="From a snapshot" font="mono" placeholder="fs_…" value={from} onChange={(e) => setFrom(e.target.value)} />
          </Field>
          <Field label="Attach to a thread" hint="Optional.">
            <Choice
              label="Attach to a thread"
              className="w-full"
              value={thread}
              onChange={setThread}
              options={[["*", "No thread"], ...(threads.data ?? []).map((t) => [t.id, t.title || t.id.slice(0, 8)] as const)]}
            />
          </Field>
        </div>

        <label className="flex items-center justify-between gap-4 rounded-lg border px-3 py-2.5">
          <span>
            <span className="block text-sm font-medium">May run on control-plane nodes</span>
            <span className="block text-xs text-muted-foreground">
              Converged nodes run the control plane too, and take only machines that allow it. For trusted work.
            </span>
          </span>
          <Switch aria-label="May run on control-plane nodes" checked={trusted} onCheckedChange={setTrusted} />
        </label>

        {problems.length > 0 && (
          <ul className="space-y-0.5 text-xs text-warning-foreground" aria-live="polite">
            {problems.map((p) => (
              <li key={p}>{p}</li>
            ))}
          </ul>
        )}
        <ErrorAlert error={create.error} />
      </DialogPanel>
      <DialogFooter variant="bare">
        <Button variant="ghost" onClick={onClose}>
          Cancel
        </Button>
        <Button type="submit" disabled={create.isPending || problems.length > 0 || !project}>
          {create.isPending && <Spinner />} Create machine
        </Button>
      </DialogFooter>
    </form>
  );
}

/** After creating: where it landed, or why it waits (§2.3). */
function Placing({ machine: created, onClose }: { machine: Machine; onClose(): void }) {
  const m = useQuery(machineQuery(created.id)).data ?? created;
  const openDrawer = useUi((s) => s.openDrawer);
  const why = m.state === "pending" || m.state === "failed" ? explainPlacement(m.error) : undefined;
  return (
    <>
      <DialogHeader>
        <DialogTitle>{m.name}</DialogTitle>
        <DialogDescription className="flex items-center gap-1.5">
          <MachineDot state={m.state} /> {machineState(m)}
        </DialogDescription>
      </DialogHeader>
      <DialogPanel>
        {m.state === "running" ? (
          <p className="flex items-center gap-2 text-sm" role="status">
            <CircleCheck className="size-4 text-success" /> Running{m.node ? ` on ${m.node}` : ""}.
          </p>
        ) : why ? (
          <PlacementNotice placement={why} />
        ) : m.state === "failed" ? (
          <p className="text-sm text-error-foreground">{m.error ?? "It failed to start."}</p>
        ) : (
          <p className="flex items-center gap-2 text-sm text-muted-foreground" role="status">
            <Spinner size="sm" /> Finding a host and starting it…
          </p>
        )}
      </DialogPanel>
      <DialogFooter variant="bare">
        <Button variant="ghost" onClick={onClose}>
          Done
        </Button>
        <Button
          variant="outline"
          disabled={m.state !== "running"}
          onClick={() => {
            openDrawer(m.id);
            onClose();
          }}
        >
          Open a terminal
        </Button>
      </DialogFooter>
    </>
  );
}
