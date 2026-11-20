// Settings → Linear (docs/board-automation.md §10.2): the org's Linear
// workspaces, each connected through a Linear app made for it, with client
// credentials, so comments and state changes show as the app. Each project
// picks the teams its boards read in its own settings.
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Plus, Trash2 } from "lucide-react";
import { useState } from "react";
import { api, call, errorMessage } from "@/api/client";
import type { LinearTeam, LinearWorkspace, Org, Project } from "@/api/types";
import { Confirm } from "@/components/confirm";
import { notify } from "@/components/notices";
import { Choice, CodeBox } from "@/components/page";
import { ProjectSettingsLinks } from "@/components/project-settings-links";
import { Field, SettingsEmpty, SettingsLoading, SettingsRow, SettingsSection } from "@/components/settings-layout";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { ago } from "@/lib/format";
import { useCurrent } from "@/lib/org";
import { SettingsPage } from "./settings";

export const linearWorkspacesQuery = (org: string) => ({
  queryKey: ["orgs", org, "linear"],
  queryFn: () => call(api.GET("/v1/orgs/{org}/linear", { params: { path: { org } } })),
});

export function LinearSettings() {
  const { org } = useCurrent();
  return (
    <SettingsPage title="Linear">
      {org ? <Workspaces org={org} /> : <SettingsLoading />}
      <ProjectSettingsLinks description="Each project picks the Linear teams its boards take issues from, in its settings." />
    </SettingsPage>
  );
}

function hookText(w: LinearWorkspace): string {
  switch (w.webhook) {
    case "registered":
      return "Changes arrive by the app's webhook.";
    case "manual":
      return "Changes arrive by a webhook added in Linear.";
    case "none":
      return w.webhook_url ? "No webhook yet: sources poll every five minutes." : "Sources poll every five minutes (the cluster has no hooks hostname for webhooks).";
  }
}

function Workspaces({ org }: { org: Org }) {
  const qc = useQueryClient();
  const admin = org.role === "owner" || org.role === "admin";
  const list = useQuery(linearWorkspacesQuery(org.id));
  const [clientId, setClientId] = useState("");
  const [secret, setSecret] = useState("");
  const [hookSecret, setHookSecret] = useState<Record<string, string>>({});
  const refresh = () => void qc.invalidateQueries({ queryKey: ["orgs", org.id, "linear"] });
  const connect = useMutation({
    mutationFn: () => call(api.POST("/v1/orgs/{org}/linear", { params: { path: { org: org.id } }, body: { client_id: clientId.trim(), client_secret: secret.trim() } })),
    onSuccess: (w) => {
      setClientId("");
      setSecret("");
      notify(`Connected ${w.name}.`);
    },
    onSettled: refresh,
  });
  const setHook = useMutation({
    mutationFn: (w: LinearWorkspace) =>
      call(api.PUT("/v1/orgs/{org}/linear/{workspace}/webhook", { params: { path: { org: org.id, workspace: w.id } }, body: { secret: hookSecret[w.id] ?? "" } })),
    onError: (e) => notify(`Failed to save the webhook's secret: ${errorMessage(e)}`),
    onSettled: refresh,
  });
  const disconnect = useMutation({
    mutationFn: (w: LinearWorkspace) => call(api.DELETE("/v1/orgs/{org}/linear/{workspace}", { params: { path: { org: org.id, workspace: w.id } } })),
    onError: (e) => notify(`Failed to disconnect: ${errorMessage(e)}`),
    onSettled: refresh,
  });
  return (
    <>
      <SettingsSection title="Workspaces" description="Linear workspaces whose issues boards can take, as each workspace's own Linear app.">
        {list.isPending ? (
          <SettingsLoading />
        ) : (list.data ?? []).length === 0 ? (
          <SettingsEmpty>No Linear workspaces connected.</SettingsEmpty>
        ) : (
          (list.data ?? []).map((w) => (
            <SettingsRow
              key={w.id}
              title={
                <span className="flex items-center gap-2">
                  {w.name}
                  <Badge variant="outline">{w.url_key}</Badge>
                </span>
              }
              description={`${hookText(w)} Connected ${ago(w.connected_at)}${w.connected_by ? ` by ${w.connected_by}` : ""}.`}
              control={
                admin && (
                  <Confirm
                    trigger={
                      <Button size="sm" variant="ghost" aria-label={`Disconnect ${w.name}`}>
                        <Trash2 />
                      </Button>
                    }
                    title={`Disconnect ${w.name}?`}
                    description="Its webhook goes, and projects stop using its teams. Cards from its issues stay, and its sources stop syncing."
                    action="Disconnect"
                    onConfirm={() => disconnect.mutate(w)}
                  />
                )
              }
            >
              {admin && w.webhook !== "registered" && w.webhook_url && (
                <div className="flex flex-col gap-2 pt-2 text-xs text-muted-foreground">
                  <span>The app couldn't add its webhook (it needs the admin scope). In Linear's settings, add a webhook for Issues to this URL, then paste its signing secret:</span>
                  <CodeBox>{w.webhook_url}</CodeBox>
                  <div className="flex gap-2">
                    <Input
                      aria-label={`${w.name} webhook signing secret`}
                      type="password"
                      placeholder="Signing secret"
                      value={hookSecret[w.id] ?? ""}
                      onChange={(e) => setHookSecret({ ...hookSecret, [w.id]: e.target.value })}
                    />
                    <Button size="sm" variant="outline" disabled={setHook.isPending} onClick={() => setHook.mutate(w)}>
                      Save
                    </Button>
                  </div>
                </div>
              )}
            </SettingsRow>
          ))
        )}
      </SettingsSection>
      {admin && (
        <SettingsSection
          title="Connect a workspace"
          description="In Linear, create an OAuth application under Settings → API, turn on client credentials, and paste its client ID and secret. No redirect URL is needed. With the admin scope allowed it registers its own webhook."
        >
          <form
            className="flex flex-col gap-3 px-3 py-3 sm:px-4"
            onSubmit={(e) => {
              e.preventDefault();
              connect.mutate();
            }}
          >
            <Field label="Client ID">
              <Input aria-label="Client ID" value={clientId} onChange={(e) => setClientId(e.target.value)} />
            </Field>
            <Field label="Client secret">
              <Input aria-label="Client secret" type="password" value={secret} onChange={(e) => setSecret(e.target.value)} />
            </Field>
            {connect.isError && <p className="text-xs text-destructive-foreground">{errorMessage(connect.error)}</p>}
            <Button type="submit" size="sm" className="self-end" disabled={connect.isPending || !clientId.trim() || !secret.trim()}>
              <Plus /> Connect
            </Button>
          </form>
        </SettingsSection>
      )}
    </>
  );
}

/** A project's Linear teams (its settings): owners add them from the org's workspaces. */
export function ProjectLinearTeams({ project, owner }: { project: Project; owner: boolean }) {
  const qc = useQueryClient();
  const key = ["projects", project.id, "linear-teams"];
  const teams = useQuery({
    queryKey: key,
    queryFn: () => call(api.GET("/v1/projects/{project}/linear-teams", { params: { path: { project: project.id } } })),
  });
  const workspaces = useQuery({ ...linearWorkspacesQuery(project.org_id), enabled: owner }).data ?? [];
  const [workspace, setWorkspace] = useState("");
  const chosen = workspaces.find((w) => w.id === workspace) ?? workspaces[0];
  const available = useQuery({
    queryKey: ["orgs", project.org_id, "linear", chosen?.id, "teams"],
    queryFn: () => call(api.GET("/v1/orgs/{org}/linear/{workspace}/teams", { params: { path: { org: project.org_id, workspace: chosen!.id } } })),
    enabled: owner && !!chosen,
  }).data ?? [];
  const [team, setTeam] = useState("");
  const have = new Set((teams.data ?? []).map((t) => t.id));
  const addable = available.filter((t) => !have.has(t.id));
  const pick = addable.find((t) => t.id === team) ?? addable[0];
  const refresh = () => void qc.invalidateQueries({ queryKey: key });
  const add = useMutation({
    mutationFn: (t: LinearTeam) => call(api.POST("/v1/projects/{project}/linear-teams", { params: { path: { project: project.id } }, body: { workspace: t.workspace, team: t.id } })),
    onError: (e) => notify(`Failed to add the team: ${errorMessage(e)}`),
    onSettled: refresh,
  });
  const remove = useMutation({
    mutationFn: (t: LinearTeam) => call(api.DELETE("/v1/projects/{project}/linear-teams/{team}", { params: { path: { project: project.id, team: t.id } } })),
    onError: (e) => notify(`Failed to remove the team: ${errorMessage(e)}`),
    onSettled: refresh,
  });
  if (!teams.data?.length && !workspaces.length) return null;
  return (
    <SettingsSection title="Linear teams" description="The Linear teams this project's boards take issues from, and move them in.">
      {(teams.data ?? []).length === 0 ? (
        <SettingsEmpty>No Linear teams yet.</SettingsEmpty>
      ) : (
        (teams.data ?? []).map((t) => (
          <SettingsRow
            key={t.id}
            title={
              <span className="flex items-center gap-2">
                <Badge variant="outline">{t.key}</Badge>
                {t.name}
              </span>
            }
            control={
              owner && (
                <Button size="sm" variant="ghost" aria-label={`Remove ${t.key}`} onClick={() => remove.mutate(t)}>
                  <Trash2 />
                </Button>
              )
            }
          />
        ))
      )}
      {owner && chosen && (
        <div className="flex flex-wrap items-center gap-2 px-3 py-3 sm:px-4">
          {workspaces.length > 1 && <Choice label="Workspace" value={chosen.id} options={workspaces.map((w): [string, string] => [w.id, w.name])} onChange={setWorkspace} />}
          {addable.length > 0 ? (
            <>
              <Choice label="Team" value={pick!.id} options={addable.map((t): [string, string] => [t.id, `${t.key} · ${t.name}`])} onChange={setTeam} />
              <Button size="sm" variant="outline" disabled={add.isPending} onClick={() => pick && add.mutate(pick)}>
                <Plus /> Add team
              </Button>
            </>
          ) : (
            <span className="text-xs text-muted-foreground">Every team of {chosen.name} is added.</span>
          )}
        </div>
      )}
    </SettingsSection>
  );
}
