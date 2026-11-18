// Settings → Secrets, after T3 Code's SecretsSettings (MIT; see
// THIRD_PARTY_NOTICES.md): the org's 1Password connections and your
// personal ones (§19.4). Each project's secret bindings (§19.5), the names its
// machines asked for that aren't bound, the machines waiting for a binding's
// approval, and what agents saved (§19.7) are in its settings. Never values.
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { KeyRound, Link2, Pencil, Plus, Power, Trash2 } from "lucide-react";
import { useState } from "react";
import { api, call, errorMessage } from "@/api/client";
import { opConnectionsQuery, opItemQuery, opItemsQuery } from "@/api/queries";
import type { BindingApproval, OpConnection, Org, Project, ProjectSecrets as Secrets, SecretSave } from "@/api/types";
import { Confirm } from "@/components/confirm";
import { ProjectSettingsLinks } from "@/components/project-settings-links";
import { Choice, CodeBox } from "@/components/page";
import { Field, SettingsEmpty, SettingsLoading, SettingsRow, SettingsSection } from "@/components/settings-layout";
import { ErrorAlert } from "@/components/error-alert";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Dialog, DialogDescription, DialogFooter, DialogHeader, DialogPanel, DialogPopup, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Spinner } from "@/components/ui/spinner";
import { Switch } from "@/components/ui/switch";
import { ago, short } from "@/lib/format";
import { useCurrent, useOnePassword } from "@/lib/org";
import { report, SettingsPage } from "./settings";

const manages = (org: Org) => org.role === "owner" || org.role === "admin";

const approvals: readonly (readonly [BindingApproval, string])[] = [
  ["none", "No approval"],
  ["first-use", "First use per machine"],
  ["every-use", "Every start"],
];
const approvalName = Object.fromEntries(approvals) as Record<BindingApproval, string>;

const NO_VAULT = "-";

export function SecretSettings() {
  const { org } = useCurrent();
  const onePassword = useOnePassword();
  if (!onePassword) {
    return (
      <SettingsPage title="Secrets">
        <SettingsSection title="1Password isn't available" icon={<Power className="size-4 text-muted-foreground" />}>
          <SettingsRow title="This cluster has 1Password turned off" data-testid="onepassword-disabled">
            <div className="mt-3 space-y-2 text-xs text-muted-foreground">
              <p>
                Turn it on in <code className="text-foreground">anastro.toml</code>, with the{" "}
                <code className="text-foreground">onepassword/kek</code> secret that{" "}
                <code className="text-foreground">anastroctl cluster bundle init</code> generates:
              </p>
              <CodeBox>{"[integrations.onepassword]\nenabled = true"}</CodeBox>
            </div>
          </SettingsRow>
        </SettingsSection>
      </SettingsPage>
    );
  }
  return (
    <SettingsPage title="Secrets">
      {org ? (
        <Connections org={org} />
      ) : (
        <SettingsSection title="1Password">
          <SettingsLoading />
        </SettingsSection>
      )}
      <ProjectSettingsLinks description="Each project binds its own secrets, approves machines' requests and decides whether agents save new ones, in its settings." />
    </SettingsPage>
  );
}

function Connections({ org }: { org: Org }) {
  const qc = useQueryClient();
  const connections = useQuery(opConnectionsQuery(org.id));
  const [connecting, setConnecting] = useState(false);
  const [editing, setEditing] = useState<OpConnection>();
  const admin = manages(org);
  const disconnect = useMutation({
    mutationFn: (id: string) => call(api.DELETE("/v1/orgs/{org}/secrets/connections/{connection}", { params: { path: { org: org.id, connection: id } } })),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: ["secrets", org.id] });
      void qc.invalidateQueries({ queryKey: ["project"] });
    },
    onError: report("Disconnecting 1Password"),
  });
  return (
    <>
      <SettingsSection
        title="1Password"
        icon={<KeyRound className="size-4 text-muted-foreground" />}
        description={`Service accounts machines' secrets are read from. The org's serve every project in ${org.name}; a personal one only threads and machines acting as you. Tokens stay on the control plane.`}
        headerAction={
          <Button size="xs" onClick={() => setConnecting(true)}>
            <Plus /> Connect 1Password
          </Button>
        }
      >
        {connections.isPending ? (
          <SettingsLoading rows={1} />
        ) : connections.isError ? (
          <SettingsEmpty>{errorMessage(connections.error)}</SettingsEmpty>
        ) : connections.data.length === 0 ? (
          <SettingsEmpty>
            Nothing connected. Create a vault for Anastro in 1Password and a service account that can read it, then connect its token.
          </SettingsEmpty>
        ) : (
          connections.data.map((c) => {
            const enabled = c.vaults.filter((v) => v.enabled);
            const write = c.vaults.find((v) => v.id === c.write_vault);
            const mine = !!c.user;
            return (
              <SettingsRow
                key={c.id}
                data-testid={`connection-${c.label}`}
                title={
                  <>
                    <span className="truncate">{c.label}</span>
                    <Badge variant="outline" size="sm">
                      {mine ? "Personal" : "Org"}
                    </Badge>
                    {c.status === "broken" && (
                      <Badge variant="error" size="sm">
                        Broken
                      </Badge>
                    )}
                  </>
                }
                description={[
                  enabled.length ? `Vaults: ${enabled.map((v) => v.name).join(", ")}` : "No vaults enabled",
                  write ? `agents save to ${write.name}` : "agents can't save",
                  `connected ${ago(c.created_at)}`,
                ].join(" · ")}
                status={
                  c.status === "broken" && (
                    <span className="block text-warning-foreground">
                      1Password refused its token{c.status_detail ? `: ${c.status_detail}` : ""}. Connect a new one and disconnect this.
                    </span>
                  )
                }
                control={
                  (mine || admin) && (
                    <>
                      <Button size="xs" variant="outline" onClick={() => setEditing(c)}>
                        <Pencil /> Vaults
                      </Button>
                      <Confirm
                        title={`Disconnect ${c.label}?`}
                        description="Its bindings go with it, and machines lose those secrets at their next check. Delete the service account in 1Password too."
                        action="Disconnect"
                        onConfirm={() => disconnect.mutate(c.id)}
                        trigger={
                          <Button size="icon-xs" variant="ghost-destructive" aria-label={`Disconnect ${c.label}`}>
                            <Trash2 />
                          </Button>
                        }
                      />
                    </>
                  )
                }
              />
            );
          })
        )}
      </SettingsSection>
      <ConnectDialog org={org} open={connecting} onClose={() => setConnecting(false)} onConnected={setEditing} />
      {editing && <VaultsDialog org={org} connection={editing} onClose={() => setEditing(undefined)} />}
    </>
  );
}

/** Paste a service account's token; then choose its vaults. */
function ConnectDialog({ org, open, onClose, onConnected }: { org: Org; open: boolean; onClose(): void; onConnected(c: OpConnection): void }) {
  const qc = useQueryClient();
  const admin = manages(org);
  const [token, setToken] = useState("");
  const [label, setLabel] = useState("");
  const [personal, setPersonal] = useState(!admin);
  const [opened, setOpened] = useState(false);
  if (open !== opened) {
    setOpened(open);
    if (open) {
      setToken("");
      setLabel("");
      setPersonal(!admin);
    }
  }
  const connect = useMutation({
    mutationFn: () =>
      call(
        api.POST("/v1/orgs/{org}/secrets/connections", {
          params: { path: { org: org.id } },
          body: { token: token.trim(), label: label.trim() || undefined, personal },
        }),
      ),
    onSuccess: (c) => {
      setToken("");
      void qc.invalidateQueries({ queryKey: ["secrets", org.id] });
      onClose();
      onConnected(c);
    },
  });
  return (
    <Dialog open={open} onOpenChange={(o) => !o && onClose()}>
      <DialogPopup className="max-w-lg">
        <DialogHeader>
          <DialogTitle>Connect 1Password</DialogTitle>
          <DialogDescription>
            A service account token, from 1Password or the <code>op</code> CLI. Service accounts can't see Personal or Private vaults: give it
            a vault of its own, with <code>write_items</code> if agents should save secrets there.
          </DialogDescription>
        </DialogHeader>
        <form
          className="flex min-h-0 flex-col"
          onSubmit={(e) => {
            e.preventDefault();
            if (token.trim()) connect.mutate();
          }}
        >
          <DialogPanel className="space-y-4">
            <CodeBox>{`op service-account create "Anastro ${org.name}" --vault "Anastro – ${org.name}:read_items,write_items"`}</CodeBox>
            <Field label="Service account token">
              <Input
                aria-label="Service account token"
                type="password"
                autoComplete="off"
                font="mono"
                placeholder="ops_…"
                value={token}
                onChange={(e) => setToken(e.target.value)}
              />
            </Field>
            <Field label="Label (optional)">
              <Input aria-label="Label" placeholder="1Password" value={label} onChange={(e) => setLabel(e.target.value)} />
            </Field>
            <label className="flex items-start justify-between gap-4 text-sm">
              <span className="space-y-1">
                <span className="block font-medium">Personal</span>
                <span className="block text-xs text-muted-foreground">
                  {admin ? "Only for threads and machines acting as you. Off: for every project in the org." : `Only org owners and admins connect ${org.name}'s own.`}
                </span>
              </span>
              <Switch aria-label="Personal" checked={personal} disabled={!admin} onCheckedChange={setPersonal} />
            </label>
            <ErrorAlert error={connect.error} />
          </DialogPanel>
          <DialogFooter variant="bare">
            <Button variant="ghost" onClick={onClose}>
              Cancel
            </Button>
            <Button type="submit" disabled={connect.isPending || !token.trim()}>
              {connect.isPending && <Spinner />}
              Connect
            </Button>
          </DialogFooter>
        </form>
      </DialogPopup>
    </Dialog>
  );
}

/** Which of the vaults the token sees the org may use, and which one agents save to. */
function VaultsDialog({ org, connection: c, onClose }: { org: Org; connection: OpConnection; onClose(): void }) {
  const qc = useQueryClient();
  const [enabled, setEnabled] = useState(() => c.vaults.filter((v) => v.enabled).map((v) => v.id));
  const [write, setWrite] = useState(c.write_vault ?? NO_VAULT);
  const writable = c.vaults.filter((v) => enabled.includes(v.id));
  const writeVault = writable.some((v) => v.id === write) ? write : NO_VAULT;
  const save = useMutation({
    mutationFn: () =>
      call(
        api.PATCH("/v1/orgs/{org}/secrets/connections/{connection}", {
          params: { path: { org: org.id, connection: c.id } },
          body: { vaults: enabled, write_vault: writeVault === NO_VAULT ? "" : writeVault },
        }),
      ),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: ["secrets", org.id] });
      onClose();
    },
  });
  return (
    <Dialog open onOpenChange={(o) => !o && onClose()}>
      <DialogPopup className="max-w-lg">
        <DialogHeader>
          <DialogTitle>{c.label}: vaults</DialogTitle>
          <DialogDescription>The vaults its token can see. Bindings can only name a field in an enabled vault.</DialogDescription>
        </DialogHeader>
        <form
          className="flex min-h-0 flex-col"
          onSubmit={(e) => {
            e.preventDefault();
            save.mutate();
          }}
        >
          <DialogPanel className="space-y-4">
            {c.vaults.length === 0 ? (
              <p className="text-sm text-muted-foreground">The token can't see any vaults. Give its service account one in 1Password.</p>
            ) : (
              <fieldset className="flex flex-col gap-2">
                <legend className="mb-1.5 text-xs font-medium">Enabled vaults</legend>
                {c.vaults.map((v) => (
                  <label key={v.id} className="flex items-center gap-2 text-sm">
                    <input
                      type="checkbox"
                      checked={enabled.includes(v.id)}
                      onChange={(e) => setEnabled(e.target.checked ? [...enabled, v.id] : enabled.filter((x) => x !== v.id))}
                    />
                    {v.name}
                  </label>
                ))}
              </fieldset>
            )}
            <Field label="Write vault" hint="Where agents' saved secrets go. Its service account needs write_items there.">
              <Choice
                label="Write vault"
                value={writeVault}
                onChange={setWrite}
                options={[[NO_VAULT, "None: agents can't save"] as const, ...writable.map((v) => [v.id, v.name] as const)]}
              />
            </Field>
            <ErrorAlert error={save.error} />
          </DialogPanel>
          <DialogFooter variant="bare">
            <Button variant="ghost" onClick={onClose}>
              Cancel
            </Button>
            <Button type="submit" disabled={save.isPending}>
              {save.isPending && <Spinner />}
              Save
            </Button>
          </DialogFooter>
        </form>
      </DialogPopup>
    </Dialog>
  );
}

/** A project's secret bindings, approvals and agents' saves (§19.5–§19.7). */
export function ProjectSecrets({ org, project }: { org: Org; project: Project }) {
  const qc = useQueryClient();
  const connections = useQuery(opConnectionsQuery(org.id)).data ?? [];
  const path = { params: { path: { project: project.id } } };
  const [binding, setBinding] = useState<{ name: string; reference?: string; approval?: BindingApproval; connection?: string }>();
  const secrets = useQuery({ queryKey: ["project", project.id, "secrets"], queryFn: () => call(api.GET("/v1/projects/{project}/secrets", path)), retry: false });
  const approvalsQ = useQuery({
    queryKey: ["project", project.id, "secret-approvals"],
    queryFn: () => call(api.GET("/v1/projects/{project}/secret-approvals", path)),
    retry: false,
  });
  const refresh = () => void qc.invalidateQueries({ queryKey: ["project", project.id] });
  const decide = useMutation({
    mutationFn: ({ approval, approve }: { approval: string; approve: boolean }) =>
      call(api.POST("/v1/projects/{project}/secret-approvals/{approval}", { params: { path: { project: project.id, approval } }, body: { approve } })),
    onSuccess: refresh,
    onError: report("Deciding the secret approval"),
  });
  const unbind = useMutation({
    mutationFn: (name: string) => call(api.DELETE("/v1/projects/{project}/secrets/{name}", { params: { path: { project: project.id, name } } })),
    onSuccess: refresh,
    onError: report("Unbinding the secret"),
  });
  const pending = (approvalsQ.data ?? []).filter((a) => a.status === "pending");
  return (
    <>
      <SettingsSection
        title="Secrets"
        icon={<KeyRound className="size-4 text-muted-foreground" />}
        description={pending.length ? `${pending.length} waiting for approval` : undefined}
        headerAction={
          <Button size="xs" variant="outline" disabled={connections.length === 0} onClick={() => setBinding({ name: "" })}>
            <Link2 /> Bind secret
          </Button>
        }
      >
        {pending.map((a) => (
          <SettingsRow
            key={a.id}
            title={
              <>
                <span className="font-mono">{a.name}</span>
                <Badge variant="warning" size="sm">
                  Waiting
                </Badge>
              </>
            }
            description={`Machine ${short(a.machine)} asked ${ago(a.created_at)}`}
            control={
              <>
                <Button size="xs" variant="outline" disabled={decide.isPending} onClick={() => decide.mutate({ approval: a.id, approve: false })}>
                  Deny
                </Button>
                <Button size="xs" disabled={decide.isPending} onClick={() => decide.mutate({ approval: a.id, approve: true })}>
                  Approve
                </Button>
              </>
            }
          />
        ))}
        {secrets.isPending ? (
          <SettingsLoading rows={1} />
        ) : secrets.isError ? (
          <SettingsEmpty>{errorMessage(secrets.error)}</SettingsEmpty>
        ) : (
          <>
            {secrets.data.bindings.length === 0 && secrets.data.needed.length === 0 && pending.length === 0 && (
              <SettingsEmpty>
                {connections.length === 0
                  ? `No secrets bound. Connect 1Password for ${org.name} in Settings → Secrets to bind some.`
                  : "No secrets bound or asked for."}
              </SettingsEmpty>
            )}
            {secrets.data.bindings.map((b) => (
              <SettingsRow
                key={b.name}
                data-testid={`binding-${project.name}-${b.name}`}
                title={
                  <>
                    <span className="font-mono">{b.name}</span>
                    {b.created_item && <Badge variant="outline">Saved by an agent</Badge>}
                  </>
                }
                description={
                  <>
                    <span className="font-mono">{b.reference}</span>
                    {` · ${approvalName[b.approval]}`}
                    {b.last_resolved_at ? ` · last read ${ago(b.last_resolved_at)}` : " · not read yet"}
                  </>
                }
                control={
                  <>
                    <Button
                      size="icon-xs"
                      variant="ghost"
                      aria-label={`Change ${b.name}`}
                      onClick={() => setBinding({ name: b.name, reference: b.reference, approval: b.approval, connection: b.connection })}
                    >
                      <Pencil />
                    </Button>
                    <Confirm
                      title={`Unbind ${b.name}?`}
                      description="Machines lose it at their next check. The item stays in 1Password."
                      action="Unbind"
                      onConfirm={() => unbind.mutate(b.name)}
                      trigger={
                        <Button size="icon-xs" variant="ghost-destructive" aria-label={`Unbind ${b.name}`}>
                          <Trash2 />
                        </Button>
                      }
                    />
                  </>
                }
              />
            ))}
            {secrets.data.needed.map((n) => (
              <SettingsRow
                key={`need:${n.name}`}
                title={
                  <>
                    <span className="font-mono">{n.name}</span>
                    <Badge variant="outline" size="sm">
                      Not bound
                    </Badge>
                  </>
                }
                description={`A machine asked for it ${ago(n.last_seen)}.`}
                control={
                  connections.length > 0 && (
                    <Button size="xs" variant="outline" onClick={() => setBinding({ name: n.name })}>
                      Bind
                    </Button>
                  )
                }
              />
            ))}
            <SaveSettings project={project} secrets={secrets.data} />
          </>
        )}
        <Saves project={project} connections={connections} />
      </SettingsSection>
      {binding && <BindDialog org={org} project={project} connections={connections} initial={binding} onClose={() => setBinding(undefined)} />}
    </>
  );
}

function SaveSettings({ project, secrets }: { project: Project; secrets: Secrets }) {
  const qc = useQueryClient();
  const s = secrets.settings;
  const put = useMutation({
    mutationFn: (next: typeof s) => call(api.PUT("/v1/projects/{project}/secret-settings", { params: { path: { project: project.id } }, body: next })),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ["project", project.id, "secrets"] }),
    onError: report("Changing the save settings"),
  });
  return (
    <SettingsRow
      title="Agents save secrets"
      description="Agents can save secrets they create (an API key, a webhook secret) to the connection's write vault, without the model seeing the value."
      control={
        <>
          {s.allow_save && (
            <Choice
              label="Save approval"
              size="xs"
              value={s.save_approval}
              disabled={put.isPending}
              onChange={(save_approval) => put.mutate({ ...s, save_approval })}
              options={[
                ["always", "Approve each save"],
                ["none", "Save without approval"],
              ]}
            />
          )}
          <Switch aria-label="Agents save secrets" checked={s.allow_save} disabled={put.isPending} onCheckedChange={(allow_save) => put.mutate({ ...s, allow_save })} />
        </>
      }
    />
  );
}

const saveStatus: Record<SecretSave["status"], { label: string; tone: "warning" | "info" | "success" | "error" | "outline" }> = {
  pending_approval: { label: "Waiting", tone: "warning" },
  queued: { label: "Saving", tone: "info" },
  saved: { label: "Saved", tone: "success" },
  failed: { label: "Failed", tone: "error" },
  rejected: { label: "Rejected", tone: "outline" },
};

/** The approval cards for what agents saved: name, kind, destination and the command, never the value. */
function Saves({ project, connections }: { project: Project; connections: OpConnection[] }) {
  const qc = useQueryClient();
  const [changing, setChanging] = useState<SecretSave>();
  const saves = useQuery({
    queryKey: ["project", project.id, "secret-saves"],
    queryFn: () => call(api.GET("/v1/projects/{project}/secret-saves", { params: { path: { project: project.id } } })),
    retry: false,
  });
  const decide = useMutation({
    mutationFn: ({ save, approve }: { save: string; approve: boolean }) =>
      call(api.POST("/v1/projects/{project}/secret-saves/{save}", { params: { path: { project: project.id, save } }, body: { approve } })),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ["project", project.id] }),
    onError: report("Deciding the save"),
  });
  // What's waiting, and the last few others, newest first.
  const shown = (saves.data ?? []).filter((s, i) => s.status === "pending_approval" || s.status === "failed" || i < 5);
  const rows = shown.map((s) => {
    const st = saveStatus[s.status];
    return (
      <SettingsRow
        key={s.id}
        data-testid={`save-${s.name}`}
        title={
          <>
            <span className="font-mono">{s.name}</span>
            <Badge variant={st.tone} size="sm">
              {st.label}
            </Badge>
            {s.replace && (
              <Badge variant="outline" size="sm">
                Replaces
              </Badge>
            )}
          </>
        }
        description={[
          `Agent's save, ${s.kind}`,
          s.host && `for ${s.host}`,
          `to ${s.reference ?? `${s.vault} · ${s.title}`}`,
          s.bind && "binds it",
          ago(s.saved_at ?? s.created_at),
        ]
          .filter(Boolean)
          .join(" · ")}
        status={
          <>
            {s.command && <code className="block truncate font-mono text-foreground">{s.command}</code>}
            {s.error && <span className="block text-error-foreground">{s.error}</span>}
          </>
        }
        control={
          s.status === "pending_approval" && (
            <>
              <Button size="xs" variant="outline" disabled={decide.isPending} onClick={() => decide.mutate({ save: s.id, approve: false })}>
                Reject
              </Button>
              <Button size="xs" variant="outline" onClick={() => setChanging(s)}>
                <Pencil /> Change
              </Button>
              <Button size="xs" disabled={decide.isPending} onClick={() => decide.mutate({ save: s.id, approve: true })}>
                Save to 1Password
              </Button>
            </>
          )
        }
      />
    );
  });
  return (
    <>
      {rows}
      {changing && (
        <ChangeSaveDialog
          project={project}
          save={changing}
          connection={connections.find((c) => c.id === changing.connection)}
          onClose={() => setChanging(undefined)}
        />
      )}
    </>
  );
}

/** Approve a save under another name, or into another enabled vault of its connection. */
function ChangeSaveDialog({ project, save: s, connection, onClose }: { project: Project; save: SecretSave; connection?: OpConnection; onClose(): void }) {
  const qc = useQueryClient();
  const vaults = connection?.vaults.filter((v) => v.enabled) ?? [];
  const [name, setName] = useState(s.name);
  const [vault, setVault] = useState(vaults.find((v) => v.name === s.vault || v.id === s.vault)?.id ?? s.vault);
  const approve = useMutation({
    mutationFn: () =>
      call(
        api.POST("/v1/projects/{project}/secret-saves/{save}", {
          params: { path: { project: project.id, save: s.id } },
          body: {
            approve: true,
            name: name.trim() !== s.name ? name.trim() : undefined,
            vault: vaults.some((v) => v.id === vault && v.name !== s.vault && v.id !== s.vault) ? vault : undefined,
          },
        }),
      ),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: ["project", project.id] });
      onClose();
    },
  });
  const valid = /^[A-Za-z_][A-Za-z0-9_]*$/.test(name.trim());
  return (
    <Dialog open onOpenChange={(o) => !o && onClose()}>
      <DialogPopup className="max-w-md">
        <DialogHeader>
          <DialogTitle>Save {s.name} as…</DialogTitle>
          <DialogDescription>
            The item is titled {project.name} · {name.trim() || s.name}
            {s.bind ? ", and the project binds that name to it" : ""}.
          </DialogDescription>
        </DialogHeader>
        <form
          className="flex min-h-0 flex-col"
          onSubmit={(e) => {
            e.preventDefault();
            if (valid) approve.mutate();
          }}
        >
          <DialogPanel className="space-y-4">
            <Field label="Name" hint="Letters, digits and _, as an environment variable.">
              <Input aria-label="Name" font="mono" value={name} onChange={(e) => setName(e.target.value)} />
            </Field>
            {vaults.length > 1 && (
              <Field label="Vault">
                <Choice label="Vault" value={vault} onChange={setVault} options={vaults.map((v) => [v.id, v.name] as const)} />
              </Field>
            )}
            <ErrorAlert error={approve.error} />
          </DialogPanel>
          <DialogFooter variant="bare">
            <Button variant="ghost" onClick={onClose}>
              Cancel
            </Button>
            <Button type="submit" disabled={approve.isPending || !valid}>
              {approve.isPending && <Spinner />}
              Save to 1Password
            </Button>
          </DialogFooter>
        </form>
      </DialogPopup>
    </Dialog>
  );
}

/** Bind a name to a field: pick a vault, an item and a field (names only), or paste an op:// reference. */
function BindDialog({
  org,
  project,
  connections,
  initial,
  onClose,
}: {
  org: Org;
  project: Project;
  connections: OpConnection[];
  initial: { name: string; reference?: string; approval?: BindingApproval; connection?: string };
  onClose(): void;
}) {
  const qc = useQueryClient();
  const usable = connections.filter((c) => c.status === "active" && c.vaults.some((v) => v.enabled));
  const [name, setName] = useState(initial.name);
  const [connection, setConnection] = useState(initial.connection ?? usable[0]?.id ?? "");
  const conn = usable.find((c) => c.id === connection);
  const vaults = conn?.vaults.filter((v) => v.enabled) ?? [];
  const [vault, setVault] = useState(vaults[0]?.id ?? "");
  const [filter, setFilter] = useState("");
  const [item, setItem] = useState<string>();
  const [reference, setReference] = useState(initial.reference ?? "");
  const [approval, setApproval] = useState<BindingApproval>(initial.approval ?? "none");
  const items = useQuery({ ...opItemsQuery(org.id, connection, vault), enabled: !!connection && !!vault });
  const fields = useQuery({ ...opItemQuery(org.id, connection, vault, item ?? ""), enabled: !!item });
  const bind = useMutation({
    mutationFn: () =>
      call(
        api.PUT("/v1/projects/{project}/secrets/{name}", {
          params: { path: { project: project.id, name: name.trim() } },
          body: { reference: reference.trim(), approval, connection: connection || undefined },
        }),
      ),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: ["project", project.id] });
      onClose();
    },
  });
  const q = filter.trim().toLowerCase();
  const matching = (items.data ?? []).filter((i) => !q || i.title.toLowerCase().includes(q)).slice(0, 50);
  const valid = /^[\w.-]{1,64}$/.test(name.trim()) && reference.trim().startsWith("op://");
  return (
    <Dialog open onOpenChange={(o) => !o && onClose()}>
      <DialogPopup className="max-w-lg">
        <DialogHeader>
          <DialogTitle>Bind a secret in {project.display_name}</DialogTitle>
          <DialogDescription>
            Machines get it as an environment variable by this name, or as the file their <code>.dwfs.toml</code> declares. Only names are
            shown here, never values.
          </DialogDescription>
        </DialogHeader>
        <form
          className="flex min-h-0 flex-col"
          onSubmit={(e) => {
            e.preventDefault();
            if (valid) bind.mutate();
          }}
        >
          <DialogPanel className="space-y-4">
            <Field label="Name">
              <Input aria-label="Name" font="mono" placeholder="STRIPE_KEY" value={name} disabled={!!initial.name} onChange={(e) => setName(e.target.value)} />
            </Field>
            {usable.length > 1 && (
              <Field label="Connection">
                <Choice
                  label="Connection"
                  value={connection}
                  onChange={(c) => {
                    setConnection(c);
                    setVault(usable.find((x) => x.id === c)?.vaults.find((v) => v.enabled)?.id ?? "");
                    setItem(undefined);
                  }}
                  options={usable.map((c) => [c.id, c.user ? `${c.label} (personal)` : c.label] as const)}
                />
              </Field>
            )}
            {vaults.length > 0 && (
              <div className="space-y-2">
                <div className="flex gap-2">
                  {vaults.length > 1 && (
                    <Choice
                      label="Vault"
                      value={vault}
                      onChange={(v) => {
                        setVault(v);
                        setItem(undefined);
                      }}
                      options={vaults.map((v) => [v.id, v.name] as const)}
                    />
                  )}
                  <Input aria-label="Find an item" placeholder={`Find an item in ${vaults.find((v) => v.id === vault)?.name ?? "the vault"}`} value={filter} onChange={(e) => setFilter(e.target.value)} />
                </div>
                <div className="max-h-48 overflow-y-auto rounded-lg border" role="listbox" aria-label="Items">
                  {items.isPending ? (
                    <div className="p-3">
                      <Spinner />
                    </div>
                  ) : items.isError ? (
                    <p className="p-3 text-xs text-error-foreground">{errorMessage(items.error)}</p>
                  ) : matching.length === 0 ? (
                    <p className="p-3 text-xs text-muted-foreground">No items{q ? " match" : ""}.</p>
                  ) : (
                    matching.map((i) => (
                      <div key={i.id}>
                        <button
                          type="button"
                          role="option"
                          aria-selected={item === i.id}
                          className="flex w-full items-center justify-between gap-2 px-3 py-1.5 text-start text-sm hover:bg-accent aria-selected:bg-accent"
                          onClick={() => setItem(item === i.id ? undefined : i.id)}
                        >
                          <span className="truncate">{i.title}</span>
                          <span className="shrink-0 text-xs text-muted-foreground">{i.category.toLowerCase().replace(/_/g, " ")}</span>
                        </button>
                        {item === i.id && (
                          <div className="flex flex-wrap gap-1.5 px-3 pb-2" aria-label={`${i.title} fields`}>
                            {fields.isPending ? (
                              <Spinner />
                            ) : fields.isError ? (
                              <span className="text-xs text-error-foreground">{errorMessage(fields.error)}</span>
                            ) : (
                              fields.data.fields.map((f) => (
                                <Button
                                  key={f.id}
                                  type="button"
                                  size="xs"
                                  variant={reference === f.reference ? "default" : "outline"}
                                  onClick={() => setReference(f.reference)}
                                >
                                  {f.section ? `${f.section} · ${f.label}` : f.label}
                                </Button>
                              ))
                            )}
                          </div>
                        )}
                      </div>
                    ))
                  )}
                </div>
              </div>
            )}
            <Field label="Reference" hint="Picked above, or paste one: op://vault/item/field.">
              <Input aria-label="Reference" font="mono" placeholder="op://vault/item/field" value={reference} onChange={(e) => setReference(e.target.value)} />
            </Field>
            <Field label="Approval" hint="Whether a project editor approves a machine's use of it.">
              <Choice<BindingApproval> label="Approval" value={approval} onChange={setApproval} options={approvals} />
            </Field>
            <ErrorAlert error={bind.error} />
          </DialogPanel>
          <DialogFooter variant="bare">
            <Button variant="ghost" onClick={onClose}>
              Cancel
            </Button>
            <Button type="submit" disabled={bind.isPending || !valid}>
              {bind.isPending && <Spinner />}
              Bind
            </Button>
          </DialogFooter>
        </form>
      </DialogPopup>
    </Dialog>
  );
}
