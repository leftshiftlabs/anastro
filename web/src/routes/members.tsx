import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { MailPlus, Users } from "lucide-react";
import { useState } from "react";
import { api, call, errorMessage } from "@/api/client";
import { invitesQuery, membersQuery, projectsQuery, whoamiQuery } from "@/api/queries";
import type { Invite, Org, OrgRole } from "@/api/types";
import { Confirm } from "@/components/confirm";
import { openNewOrg } from "@/components/new-org";
import { Choice, CodeBox, CopyButton } from "@/components/page";
import { ErrorOrStepUp, inlineStepUp } from "@/components/step-up";
import { Field, SettingsEmpty, SettingsLoading, SettingsRow, SettingsSection } from "@/components/settings-layout";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Dialog, DialogDescription, DialogFooter, DialogHeader, DialogPanel, DialogPopup, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { ago } from "@/lib/format";
import { enrollLink, newDeviceKey, reachableNodes } from "@/lib/phone-link";
import { useCurrent } from "@/lib/org";
import { report, SettingsPage } from "./settings";

const roles: readonly (readonly [OrgRole, string])[] = [
  ["owner", "Owner"],
  ["admin", "Admin"],
  ["member", "Member"],
  ["viewer", "Viewer"],
];

const manages = (org?: Org) => org?.role === "owner" || org?.role === "admin";

/** Settings → Members (§18.3, §18.8): who's in the org, their roles, invites. */
export function MemberSettings() {
  const { org } = useCurrent();
  return (
    <SettingsPage title="Members">
      {!org ? (
        <SettingsSection title="Members">
          <SettingsLoading />
        </SettingsSection>
      ) : (
        <>
          <Members org={org} />
          {!org.personal && manages(org) && <Invites org={org} />}
        </>
      )}
    </SettingsPage>
  );
}

function Members({ org }: { org: Org }) {
  const qc = useQueryClient();
  const navigate = useNavigate();
  const me = useQuery(whoamiQuery).data;
  const members = useQuery(membersQuery(org.id));
  const admin = manages(org);
  const setRole = useMutation({
    mutationFn: ({ user, role }: { user: string; role: OrgRole }) =>
      call(api.PUT("/v1/orgs/{org}/members/{user}", { params: { path: { org: org.id, user } }, body: { role } })),
    onSuccess: (list) => qc.setQueryData(membersQuery(org.id).queryKey, list),
    onError: report("Changing the role"),
  });
  const remove = useMutation({
    mutationFn: (user: string) => call(api.DELETE("/v1/orgs/{org}/members/{user}", { params: { path: { org: org.id, user } } })),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ["orgs", org.id, "members"] }),
    onError: report("Removing"),
  });
  const leave = useMutation({
    mutationFn: () => call(api.POST("/v1/orgs/{org}/leave", { params: { path: { org: org.id } } })),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: ["orgs"] });
      void qc.invalidateQueries({ queryKey: ["projects"] });
      void navigate({ to: "/" });
    },
    onError: report("Leaving"),
  });
  const myId = me?.kind === "user" ? me.id : undefined;
  return (
    <SettingsSection
      title={`Members of ${org.name}`}
      icon={<Users className="size-4 text-muted-foreground" />}
      description={
        org.personal
          ? (
              <>
                Your personal org: only you are in it.{" "}
                <button type="button" className="text-foreground underline underline-offset-2" onClick={openNewOrg}>
                  Create a shared org
                </button>{" "}
                to work with others.
              </>
            )
          : "Owners and admins manage members, invites and inference accounts; members work in projects; viewers read."
      }
    >
      {members.isPending ? (
        <SettingsLoading />
      ) : members.isError ? (
        <SettingsEmpty>{errorMessage(members.error)}</SettingsEmpty>
      ) : (
        members.data.map((m) => {
          const self = m.user_id === myId;
          return (
            <SettingsRow
              key={m.user_id}
              data-testid={`member-${m.name}`}
              title={
                <>
                  {m.name}
                  {self && <Badge variant="info">you</Badge>}
                </>
              }
              description={`joined ${ago(m.created_at)}`}
              control={
                <>
                  {admin && !self && !org.personal ? (
                    <Choice
                      label={`Role of ${m.name}`}
                      size="xs"
                      value={m.role as OrgRole}
                      // Only owners make owners.
                      options={roles.filter(([r]) => r !== "owner" || org.role === "owner" || m.role === "owner")}
                      onChange={(role) => setRole.mutate({ user: m.user_id, role })}
                    />
                  ) : (
                    <Badge variant="outline" className="capitalize">
                      {m.role}
                    </Badge>
                  )}
                  {admin && !self && !org.personal && (
                    <Confirm
                      title={`Remove ${m.name} from ${org.name}?`}
                      description="They lose access to its projects, threads and machines."
                      action="Remove"
                      onConfirm={() => remove.mutate(m.user_id)}
                      trigger={
                        <Button size="xs" variant="destructive-outline">
                          Remove
                        </Button>
                      }
                    />
                  )}
                  {self && !org.personal && (
                    <Confirm
                      title={`Leave ${org.name}?`}
                      description="You lose access to its projects until someone invites you again."
                      action="Leave"
                      onConfirm={() => leave.mutate()}
                      trigger={
                        <Button size="xs" variant="outline">
                          Leave
                        </Button>
                      }
                    />
                  )}
                </>
              }
            />
          );
        })
      )}
    </SettingsSection>
  );
}

function Invites({ org }: { org: Org }) {
  const qc = useQueryClient();
  const invites = useQuery(invitesQuery(org.id));
  const withdraw = useMutation({
    mutationFn: (id: string) => call(api.DELETE("/v1/orgs/{org}/invites/{id}", { params: { path: { org: org.id, id } } })),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ["orgs", org.id, "invites"] }),
    onError: report("Withdrawing"),
  });
  const projects = useQuery(projectsQuery).data ?? [];
  const projectName = (id?: string | null) => projects.find((p) => p.id === id)?.name ?? id;
  return (
    <SettingsSection
      title="Invites"
      icon={<MailPlus className="size-4 text-muted-foreground" />}
      description="Single-use links that expire after 7 days. Send them yourself: Anastro doesn't email."
      headerAction={<InviteDialog org={org} />}
    >
      {invites.isPending ? (
        <SettingsLoading rows={1} />
      ) : invites.isError ? (
        <SettingsEmpty>{errorMessage(invites.error)}</SettingsEmpty>
      ) : invites.data.length === 0 ? (
        <SettingsEmpty>No pending invites.</SettingsEmpty>
      ) : (
        invites.data.map((i) => (
          <SettingsRow
            key={i.id}
            data-testid={`invite-${i.email}`}
            title={i.email}
            description={`${i.role}${i.project ? ` · ${i.project_role ?? "editor"} on ${projectName(i.project)}` : ""} · expires ${new Date(i.expires_at).toLocaleDateString()}`}
            control={
              <Button size="xs" variant="ghost" onClick={() => withdraw.mutate(i.id)}>
                Withdraw
              </Button>
            }
          />
        ))
      )}
    </SettingsSection>
  );
}

/** Invite someone by email: a link to send them (§18.3). */
function InviteDialog({ org }: { org: Org }) {
  const qc = useQueryClient();
  const projects = (useQuery(projectsQuery).data ?? []).filter((p) => p.org_id === org.id);
  const [open, setOpen] = useState(false);
  const [email, setEmail] = useState("");
  const [role, setRole] = useState<OrgRole>("member");
  const [project, setProject] = useState("*");
  const [projectRole, setProjectRole] = useState("editor");
  const [sent, setSent] = useState<{ invite: Invite; link: string }>();
  const invite = useMutation({
    // The link carries a key this browser makes; the cluster keeps only its
    // public half, and admits it only to redeem itself (§18.3).
    mutationFn: async () => {
      const { seed, endpointId } = await newDeviceKey();
      const created = await call(
        api.POST("/v1/orgs/{org}/invites", {
          params: { path: { org: org.id } },
          body: {
            email: email.trim(),
            role,
            endpoint_id: endpointId,
            ...(project !== "*" ? { project, project_role: projectRole } : {}),
          },
        }),
      );
      const nodes = await reachableNodes(created.nodes ?? []);
      return { invite: created, link: enrollLink(seed, "cluster", nodes) };
    },
    onSuccess: (s) => {
      setSent(s);
      void qc.invalidateQueries({ queryKey: ["orgs", org.id, "invites"] });
    },
    meta: inlineStepUp,
  });
  const reset = () => {
    setSent(undefined);
    setEmail("");
    invite.reset();
  };
  const link = sent?.link;
  return (
    <>
      <Button
        size="xs"
        onClick={() => {
          reset();
          setOpen(true);
        }}
      >
        <MailPlus /> Invite
      </Button>
      <Dialog open={open} onOpenChange={setOpen}>
        <DialogPopup className="max-w-md">
          {sent && link ? (
            <>
              <DialogHeader>
                <DialogTitle>Invite link for {sent.invite.email}</DialogTitle>
                <DialogDescription>
                  Send it privately. It opens in the Anastro app, or with anastroctl login --enroll. It works once, until{" "}
                  {new Date(sent.invite.expires_at).toLocaleString()}.
                </DialogDescription>
              </DialogHeader>
              <DialogPanel>
                <CodeBox data-testid="invite-link">{link}</CodeBox>
              </DialogPanel>
              <DialogFooter variant="bare">
                <Button variant="ghost" onClick={reset}>
                  Invite someone else
                </Button>
                <CopyButton text={link} label="Copy link" />
              </DialogFooter>
            </>
          ) : (
            <form
              className="flex min-h-0 flex-col"
              onSubmit={(e) => {
                e.preventDefault();
                invite.mutate();
              }}
            >
              <DialogHeader>
                <DialogTitle>Invite to {org.name}</DialogTitle>
                <DialogDescription>They accept in the Anastro app or anastroctl, which signs their device in.</DialogDescription>
              </DialogHeader>
              <DialogPanel>
                <Field label="Email">
                  <Input
                    aria-label="Email"
                    type="email"
                    autoFocus
                    placeholder="alice@example.com"
                    value={email}
                    onChange={(e) => setEmail(e.target.value)}
                  />
                </Field>
                <Field label="Role in the org">
                  <Choice<OrgRole>
                    label="Role"
                    className="w-full"
                    value={role}
                    onChange={setRole}
                    options={roles.filter(([r]) => r !== "owner" || org.role === "owner")}
                  />
                </Field>
                {projects.length > 0 && (
                  <div className="grid grid-cols-2 gap-3">
                    <Field label="Also add to a project">
                      <Choice
                        label="Project"
                        className="w-full"
                        value={project}
                        onChange={setProject}
                        options={[["*", "No project"], ...projects.map((p) => [p.id, p.display_name] as const)]}
                      />
                    </Field>
                    <Field label="Project role">
                      <Choice
                        label="Project role"
                        className="w-full"
                        disabled={project === "*"}
                        value={projectRole}
                        onChange={setProjectRole}
                        options={[
                          ["owner", "Owner"],
                          ["editor", "Editor"],
                          ["viewer", "Viewer"],
                        ]}
                      />
                    </Field>
                  </div>
                )}
                <ErrorOrStepUp error={invite.error} retry={() => invite.mutate()} />
              </DialogPanel>
              <DialogFooter variant="bare">
                <Button variant="ghost" onClick={() => setOpen(false)}>
                  Cancel
                </Button>
                <Button type="submit" disabled={!email.trim() || invite.isPending}>
                  Create invite
                </Button>
              </DialogFooter>
            </form>
          )}
        </DialogPopup>
      </Dialog>
    </>
  );
}
