// Settings → General, for the org (§18.8): the orgs you're in, switching between them, a new
// one, and the current org's name. Owners rename and delete a shared org.
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { Building2, Plus, Trash2 } from "lucide-react";
import { useState } from "react";
import { api, call, errorMessage } from "@/api/client";
import { orgsQuery } from "@/api/queries";
import type { Org } from "@/api/types";
import { Confirm } from "@/components/confirm";
import { openNewOrg, orgSlug } from "@/components/new-org";
import { SettingsLoading, SettingsRow, SettingsSection } from "@/components/settings-layout";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { useCurrent } from "@/lib/org";
import { useUi } from "@/lib/store";
import { report, SettingsPage } from "./settings";

export function OrgSettings() {
  const { org } = useCurrent();
  return (
    <SettingsPage title="General">
      <YourOrgs />
      {org ? <ThisOrg key={org.id} org={org} /> : <SettingsLoading rows={1} />}
    </SettingsPage>
  );
}

function YourOrgs() {
  const { org: current, orgs } = useCurrent();
  const navigate = useNavigate();
  const setOrg = useUi((s) => s.setOrg);
  return (
    <SettingsSection
      title="Your orgs"
      icon={<Building2 className="size-4 text-muted-foreground" />}
      description="Each org has its own projects, members, GitHub installations, inference accounts and secrets. Your personal org is only yours."
      headerAction={
        <Button size="xs" variant="outline" onClick={openNewOrg}>
          <Plus />
          New org
        </Button>
      }
    >
      {orgs.length === 0 ? (
        <SettingsLoading rows={1} />
      ) : (
        orgs.map((o) => (
          <SettingsRow
            key={o.id}
            data-testid={`org-${o.name}`}
            title={
              <>
                <span className="font-mono">{o.name}</span>
                {o.personal && <Badge variant="outline">personal</Badge>}
                {o.id === current?.id && <Badge variant="info">current</Badge>}
              </>
            }
            description={o.role ? `You're ${o.role === "admin" || o.role === "owner" ? "an" : "a"} ${o.role}` : undefined}
            control={
              o.id !== current?.id && (
                <Button size="xs" variant="ghost" onClick={() => void navigate({ to: "/settings/org" }).then(() => setOrg(o.id))}>
                  Switch
                </Button>
              )
            }
          />
        ))
      )}
    </SettingsSection>
  );
}

function ThisOrg({ org }: { org: Org }) {
  const qc = useQueryClient();
  const navigate = useNavigate();
  const setOrg = useUi((s) => s.setOrg);
  const { orgs } = useCurrent();
  const owner = org.role === "owner";
  const [name, setName] = useState(org.name);
  const rename = useMutation({
    mutationFn: (name: string) => call(api.PATCH("/v1/orgs/{org}", { params: { path: { org: org.id } }, body: { name } })),
    onSuccess: () => void qc.invalidateQueries({ queryKey: orgsQuery.queryKey }),
  });
  const remove = useMutation({
    mutationFn: () => call(api.DELETE("/v1/orgs/{org}", { params: { path: { org: org.id } } })),
    onSuccess: async () => {
      const personal = orgs.find((o) => o.personal);
      await navigate({ to: "/" });
      if (personal) setOrg(personal.id);
      void qc.invalidateQueries({ queryKey: orgsQuery.queryKey });
      void qc.invalidateQueries({ queryKey: ["projects"] });
    },
    onError: report(`Deleting ${org.name}`),
  });
  const slug = name.replace(/-+$/, "");
  const dirty = slug !== org.name;
  return (
    <SettingsSection title={org.name} icon={<Building2 className="size-4 text-muted-foreground" />}>
      <SettingsRow
        title="Name"
        description={owner ? "Lowercase letters, digits and dashes, unique on this cluster." : "Only an owner renames the org."}
        control={
          <form
            className="flex items-center gap-2"
            onSubmit={(e) => {
              e.preventDefault();
              if (dirty && slug) rename.mutate(slug);
            }}
          >
            <Input
              aria-label="Org name"
              font="mono"
              size="sm"
              className="w-48"
              disabled={!owner}
              value={name}
              onChange={(e) => {
                setName(orgSlug(e.target.value));
                rename.reset();
              }}
            />
            {owner && (
              <Button size="xs" type="submit" variant="outline" disabled={!dirty || !slug || rename.isPending}>
                Rename
              </Button>
            )}
          </form>
        }
      >
        {rename.isError && <p className="mt-2 text-xs text-destructive-foreground">{errorMessage(rename.error)}</p>}
      </SettingsRow>
      {owner && !org.personal && (
        <SettingsRow
          title="Delete org"
          description="Removes its projects, members and workspaces, and destroys its workspace key, so no new reads of its files start. Refused while it still has machines."
          control={
            <Confirm
              title={`Delete ${org.name}?`}
              description="Its projects, memberships and workspace files go with it. This can't be undone."
              action="Delete"
              onConfirm={() => remove.mutate()}
              trigger={
                <Button size="xs" variant="destructive-outline" disabled={remove.isPending}>
                  <Trash2 />
                  Delete
                </Button>
              }
            />
          }
        />
      )}
    </SettingsSection>
  );
}
