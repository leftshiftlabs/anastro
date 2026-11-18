import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { ChevronDown, FileDiff, Hexagon, PanelRight, Pause, Pin, PinOff, Play, ShieldAlert, SquareTerminal, Trash2, Unlink } from "lucide-react";
import { useMachineAction } from "@/api/machines";
import { api, call, errorMessage } from "@/api/client";
import { notify } from "./notices";
import { machineHistoryQuery, machinePackageRefusalsQuery } from "@/api/queries";
import type { Machine, PackageRefusal } from "@/api/types";
import { bytes, duration, ago, short } from "@/lib/format";
import { useUi } from "@/lib/store";
import { cn } from "@/lib/utils";
import { ConfirmDialog } from "./confirm";
import { MachineDot, machineStartState, machineState, resuming } from "./state";
import { Badge } from "./ui/badge";
import { Button } from "./ui/button";
import { Menu, MenuItem, MenuPopup, MenuSeparator, MenuTrigger } from "./ui/menu";
import { Popover, PopoverPopup, PopoverTitle, PopoverTrigger } from "./ui/popover";
import { Spinner } from "./ui/spinner";

const live = (m: Machine) => m.state !== "destroying" && m.state !== "destroyed" && m.desired_state !== "destroyed";

/** Spin down or resume, detach, open a terminal, destroy (§15.3). */
export function MachineActions({ machine: m, size = "xs" }: { machine: Machine; size?: "xs" | "sm" }) {
  const act = useMachineAction();
  const openDrawer = useUi((s) => s.openDrawer);
  const [destroying, setDestroying] = useState(false);
  if (!live(m)) return null;
  const running = m.desired_state === "running";
  return (
    <div className="flex flex-wrap gap-1">
      {running ? (
        <Button variant="outline" size={size} onClick={() => act.mutate({ kind: "spin-down", machine: m })}>
          <Pause className="size-3" /> Spin down
        </Button>
      ) : (
        <Button variant="outline" size={size} onClick={() => act.mutate({ kind: "resume", machine: m })}>
          <Play className="size-3" /> Resume
        </Button>
      )}
      <Button variant="outline" size={size} onClick={() => openDrawer(m.id)} disabled={m.state !== "running"}>
        <SquareTerminal className="size-3" /> Terminal
      </Button>
      {m.thread && (
        <Button variant="outline" size={size} onClick={() => act.mutate({ kind: "detach", machine: m })}>
          <Unlink className="size-3" /> Detach
        </Button>
      )}
      {m.created_by.kind === "thread" && <Button variant="outline" size={size} onClick={() => act.mutate({ kind: "retention", machine: m, retained: !m.retained })}>
        {m.retained ? "Allow archive expiry" : "Keep after archive"}
      </Button>}
      <Button
        size={size}
        variant="destructive-outline"
        onClick={() => setDestroying(true)}
      >
        <Trash2 className="size-3" /> Destroy
      </Button>
      <ConfirmDialog
        open={destroying}
        onOpenChange={setDestroying}
        title={`Destroy ${m.name}?`}
        description="Its disk goes with it; its files are kept only in its snapshots."
        action="Destroy"
        onConfirm={() => act.mutate({ kind: "destroy", machine: m })}
      />
    </div>
  );
}

/**
 * A machine attached to the thread, in its header (§14.4), whose menu shows it
 * in the panel, opens its terminal, spins it down or resumes it, and detaches
 * it: it keeps running and stays in the project, so that needs no confirming.
 */
export function MachineChip({ machine: m }: { machine: Machine }) {
  const { inspector, inspect } = useUi();
  const act = useMachineAction();
  const selected = inspector.machine === m.id;
  const running = m.desired_state === "running";
  return (
    <Menu>
      <MenuTrigger
        className={cn(
          "group/chip flex min-h-7 max-w-full shrink-0 cursor-pointer items-center gap-1.5 whitespace-nowrap rounded-md border px-2 py-0.5 text-xs hover:bg-accent data-popup-open:bg-accent",
          selected && "border-primary",
        )}
      >
        <Hexagon className="size-3 shrink-0 text-muted-foreground" />
        <span className="min-w-0 truncate font-medium">{m.name}</span>
        <span className="shrink-0 text-muted-foreground">· {machineState(m)}</span>
        <MachineDot state={m.state} />
        <ChevronDown className="size-3 shrink-0 text-muted-foreground" />
      </MenuTrigger>
      <MenuPopup align="start">
        <MenuItem onClick={() => inspect("machine", m.id)}>
          <PanelRight /> Show in panel
        </MenuItem>
        <MenuItem disabled={m.state !== "running"} onClick={() => inspect("term", m.id)}>
          <SquareTerminal /> Open terminal
        </MenuItem>
        {live(m) &&
          (running ? (
            <MenuItem onClick={() => act.mutate({ kind: "spin-down", machine: m })}>
              <Pause /> Spin down
            </MenuItem>
          ) : (
            <MenuItem onClick={() => act.mutate({ kind: "resume", machine: m })}>
              <Play /> Resume
            </MenuItem>
          ))}
        <MenuSeparator />
        <MenuItem onClick={() => act.mutate({ kind: "detach", machine: m })}>
          <Unlink /> Detach from thread
        </MenuItem>
      </MenuPopup>
    </Menu>
  );
}

/** Startup progress stays one line; names and host placement are available in the details. */
export function ResumingBanner({ machines }: { machines: Machine[] }) {
  const waking = machines.filter(resuming);
  if (waking.length === 0) return null;
  const starting = waking.filter((m) => machineStartState(m) === "starting").length;
  const label = waking.length === 1
    ? `${starting ? "Starting" : "Resuming"} ${waking[0].name}`
    : starting === waking.length
      ? `Starting ${waking.length} machines`
      : starting === 0
        ? `Resuming ${waking.length} machines`
        : `${starting} starting · ${waking.length - starting} resuming`;
  return (
    <div className="flex min-w-0 shrink-0 items-center gap-3 border-b border-border/60 bg-muted/30 px-4 py-1.5 text-sm text-foreground">
      <div role="status" className="flex min-w-0 flex-1 items-center gap-2">
        <Spinner size="sm" tone="muted" role="presentation" aria-hidden className="shrink-0" />
        <span className="truncate">{label}</span>
      </div>
      <Popover>
        <PopoverTrigger render={<Button variant="ghost" size="sm" aria-label="Machine startup details" />}>
          Details <ChevronDown className="size-3.5" />
        </PopoverTrigger>
        <PopoverPopup align="end" width="lg" padding="compact">
          <PopoverTitle className="px-1 py-2">Machine startup</PopoverTitle>
          <ul className="max-h-72 overflow-y-auto divide-y divide-border/60" aria-label="Starting and resuming machines">
            {waking.map((m) => (
              <li key={m.id} className="flex items-start justify-between gap-4 px-1 py-3 text-sm">
                <div className="min-w-0">
                  <p className="wrap-anywhere font-medium">{m.name}</p>
                  <p className="mt-0.5 text-xs text-muted-foreground">{m.node ? `Host ${m.node}` : "Waiting for a host"}</p>
                </div>
                <span className="shrink-0">{machineStartState(m) === "starting" ? "Starting" : "Resuming"}</span>
              </li>
            ))}
          </ul>
        </PopoverPopup>
      </Popover>
    </div>
  );
}

/** A label and its value, as T3 Code's settings rows lay them out. */
function Row({ label, children, mono }: { label: string; children: React.ReactNode; mono?: boolean }) {
  return (
    <div data-slot="settings-row" className="flex min-h-9 items-center justify-between gap-4 px-3 py-2 text-xs">
      <dt className="shrink-0 text-muted-foreground">{label}</dt>
      <dd className={cn("min-w-0 truncate text-right text-foreground", mono && "font-mono text-2xs")}>{children}</dd>
    </div>
  );
}

const GROUP =
  "relative overflow-visible rounded-xl border border-border/60 bg-card/40 text-foreground shadow-xs/5 [&>*+*]:border-t [&>*+*]:border-border/50";

/** T3 Code's settings group: a titled card of divided rows. */
function Group({ title, children, list }: { title: string; children: React.ReactNode; list?: boolean }) {
  return (
    <section className="space-y-1.5" aria-label={title}>
      <h3 className="px-1 font-medium text-muted-foreground text-xs">{title}</h3>
      {list ? (
        <ul data-slot="settings-group" className={GROUP}>
          {children}
        </ul>
      ) : (
        <dl data-slot="settings-group" className={GROUP}>
          {children}
        </dl>
      )}
    </section>
  );
}

/** Its snapshots, newest first; each opens its change in the Diff tab. */
function Snapshots({ machine: m }: { machine: Machine }) {
  const history = useQuery({ ...machineHistoryQuery(m.id, m.head), enabled: !!m.workspace });
  const inspectDiff = useUi((s) => s.inspectDiff);
  const cache = useQueryClient();
  const pins = useQuery({ queryKey: ["snapshot-pins", m.id], enabled: !!m.workspace,
    queryFn: () => call(api.GET("/v1/machines/{id}/pins", { params: { path: { id: m.id } } })) });
  const pin = useMutation({ mutationFn: async ({ fs_id, remove }: { fs_id: string; remove: boolean }) => {
    const params = { path: { id: m.id, fs_id } };
    if (remove) await call(api.DELETE("/v1/machines/{id}/pins/{fs_id}", { params }));
    else await call(api.PUT("/v1/machines/{id}/pins/{fs_id}", { params, body: {} }));
  }, onSuccess: () => cache.invalidateQueries({ queryKey: ["snapshot-pins", m.id] }),
    onError: (e) => notify(`Couldn't change the snapshot pin: ${errorMessage(e)}`) });
  const list = (history.data ?? []).slice(0, 8);
  if (!m.workspace || list.length === 0) return null;
  return (
    <Group title="Snapshots" list>
      {list.map((s) => (
        <li key={s.fs_id} className="flex items-center">
          <button
            type="button"
            disabled={!s.parent}
            aria-label={`Diff snapshot ${short(s.fs_id, 12)}`}
            onClick={() => s.parent && inspectDiff(m.id, { from: s.parent, to: s.fs_id })}
            className="flex h-9 w-full cursor-pointer items-center gap-2 px-3 text-left text-xs first:rounded-t-xl hover:bg-accent/60 disabled:cursor-default disabled:hover:bg-transparent"
          >
            <FileDiff className="size-3.5 shrink-0 text-muted-foreground" />
            <span className="min-w-0 flex-1 truncate font-mono text-2xs">{short(s.fs_id, 16)}</span>
            {s.head && (
              <Badge variant="info" size="sm">
                head
              </Badge>
            )}
            <span className="shrink-0 tabular-nums text-muted-foreground">
              {s.committed_at ? ago(s.committed_at) : s.state}
            </span>
          </button>
          <Button variant="ghost" size="icon-xs" disabled={pin.isPending || pins.isPending || pins.isError}
            aria-label={pins.data?.some((p) => p.snapshot === s.fs_id) ? "Unpin snapshot" : "Pin snapshot"}
            title={pins.data?.some((p) => p.snapshot === s.fs_id) ? "Remove your retention pin" : "Keep this snapshot until you unpin it"}
            onClick={() => pin.mutate({ fs_id: s.fs_id, remove: pins.data?.some((p) => p.snapshot === s.fs_id) ?? false })}>
            {pins.data?.some((p) => p.snapshot === s.fs_id) ? <PinOff className="size-3.5" /> : <Pin className="size-3.5" />}
          </Button>
        </li>
      ))}
    </Group>
  );
}

/** What a refusal was for, and why. */
export function refusalText(r: PackageRefusal): { what: string; why: string } {
  const sep = r.ecosystem === "npm" || r.ecosystem === "Go" ? "@" : r.ecosystem === "Maven" ? ":" : " ";
  const what = r.version ? `${r.package}${sep}${r.version}` : r.package;
  const ids = r.ids.length ? ` (${r.ids.join(", ")})` : "";
  const why =
    r.reason === "unchecked"
      ? "refused: OSV couldn't be reached to check it"
      : r.action === "left_out"
        ? `malware${ids}, left out of its versions`
        : `malware${ids}, download refused`;
  return { what, why };
}

/** What the package firewall turned away for it, newest first (`docs/package-firewall.md`). */
function PackageRefusals({ machine: m }: { machine: Machine }) {
  const refusals = useQuery(machinePackageRefusalsQuery(m.id));
  const list = (refusals.data ?? []).slice(0, 8);
  if (list.length === 0) return null;
  return (
    <Group title="Package firewall" list>
      {list.map((r, i) => {
        const { what, why } = refusalText(r);
        return (
          <li key={`${r.at}-${i}`} className="flex min-h-9 items-center gap-2 px-3 py-2 text-xs" title={`${r.ecosystem} ${what}: ${why}`}>
            <ShieldAlert className="size-3.5 shrink-0 text-destructive-foreground" />
            <Badge variant="outline" size="sm">
              {r.ecosystem}
            </Badge>
            <span className="min-w-0 flex-1 truncate">
              <span className="font-mono text-2xs">{what}</span> <span className="text-muted-foreground">{why}</span>
            </span>
            <span className="shrink-0 tabular-nums text-muted-foreground">{ago(r.at)}</span>
          </li>
        );
      })}
    </Group>
  );
}

/** The Machine tab: what a machine is and where it runs, with its actions (§15.3). */
export function MachineDetails({ machine: m, names }: { machine: Machine; names?: Map<string, string> }) {
  const who = (id: string) => names?.get(id) ?? short(id);
  return (
    <div className="space-y-5 px-4 pt-1 pb-6">
      <div className="space-y-3">
        <div className="flex min-w-0 items-center gap-2">
          <MachineDot state={m.state} />
          <h2 className="min-w-0 truncate font-semibold text-base text-foreground">{m.name}</h2>
          <span className="shrink-0 text-muted-foreground text-xs">{machineState(m)}</span>
        </div>
        {m.error && (
          <p className="rounded-lg border border-destructive/32 bg-error-surface px-3 py-2 text-error-foreground text-xs">
            {m.error}
          </p>
        )}
        <MachineActions machine={m} />
      </div>
      <Group title="Details">
        <Row label="Host">{m.node ?? "—"}</Row>
        <Row label="Environment">{m.environment.kind === "nix" ? m.environment.flake : m.environment.kind}</Row>
        {!!m.capabilities?.length && <Row label="Capabilities">{m.capabilities.join(", ")}</Row>}
        <Row label="Resources">
          {m.resources.cpus} CPU · {bytes(m.resources.memory_bytes)} · {bytes(m.resources.disk_bytes)}
        </Row>
        <Row label="Address">{m.ip ?? "—"}</Row>
        <Row label="Last activity">{ago(m.last_activity)}</Row>
        <Row label="Running for">{m.state === "running" ? duration(m.running_since) : "—"}</Row>
      </Group>
      <Group title="Ownership">
        <Row label="Owner">{who(m.owner)}</Row>
        <Row label="Created by">
          {m.created_by.kind.replace("_", " ")} {m.created_by.kind === "user" ? who(m.created_by.id) : short(m.created_by.id)}
        </Row>
      </Group>
      <PackageRefusals machine={m} />
      <Snapshots machine={m} />
      <Group title="Identifiers">
        <Row label="ID" mono>
          {m.id}
        </Row>
        <Row label="Head" mono>
          {m.head ?? "—"}
        </Row>
      </Group>
    </div>
  );
}
