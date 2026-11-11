// Settings → Secrets, after T3 Code's SecretsSettings (MIT; see
// THIRD_PARTY_NOTICES.md): each project's secret bindings (§19.5), the names
// its machines asked for that aren't bound, and the machines waiting for a
// binding's approval, to approve or deny.
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, call, errorMessage } from "@/api/client";
import { projectsQuery } from "@/api/queries";
import type { Project } from "@/api/types";
import { SettingsEmpty, SettingsLoading, SettingsRow, SettingsSection } from "@/components/settings-layout";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { ago, short } from "@/lib/format";
import { report, SettingsPage } from "./settings";

export function SecretSettings() {
  const projects = useQuery(projectsQuery);
  return (
    <SettingsPage title="Secrets">
      {projects.isPending ? (
        <SettingsSection title="Projects">
          <SettingsLoading />
        </SettingsSection>
      ) : projects.isError ? (
        <SettingsSection title="Projects">
          <SettingsEmpty>{errorMessage(projects.error)}</SettingsEmpty>
        </SettingsSection>
      ) : projects.data.length === 0 ? (
        <SettingsSection title="Projects">
          <SettingsEmpty>No projects yet.</SettingsEmpty>
        </SettingsSection>
      ) : (
        projects.data.map((p) => <ProjectSecrets key={p.id} project={p} />)
      )}
    </SettingsPage>
  );
}

function ProjectSecrets({ project }: { project: Project }) {
  const qc = useQueryClient();
  const path = { params: { path: { project: project.id } } };
  const secrets = useQuery({ queryKey: ["project", project.id, "secrets"], queryFn: () => call(api.GET("/v1/projects/{project}/secrets", path)), retry: false });
  const approvals = useQuery({
    queryKey: ["project", project.id, "secret-approvals"],
    queryFn: () => call(api.GET("/v1/projects/{project}/secret-approvals", path)),
    retry: false,
  });
  const decide = useMutation({
    mutationFn: ({ approval, approve }: { approval: string; approve: boolean }) =>
      call(api.POST("/v1/projects/{project}/secret-approvals/{approval}", { params: { path: { project: project.id, approval } }, body: { approve } })),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ["project", project.id] }),
    onError: report("Deciding the secret approval"),
  });
  const pending = (approvals.data ?? []).filter((a) => a.status === "pending");
  return (
    <SettingsSection title={project.name} description={pending.length ? `${pending.length} waiting for approval` : undefined}>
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
      ) : secrets.data.bindings.length === 0 && secrets.data.needed.length === 0 && pending.length === 0 ? (
        <SettingsEmpty>No secrets bound or asked for.</SettingsEmpty>
      ) : (
        <>
          {secrets.data.bindings.map((b) => (
            <SettingsRow
              key={b.name}
              title={<span className="font-mono">{b.name}</span>}
              description={
                <>
                  <span className="font-mono">{b.reference}</span>
                  {b.last_resolved_at ? ` · last read ${ago(b.last_resolved_at)}` : " · not read yet"}
                </>
              }
              control={b.created_item ? <Badge variant="outline">Saved by an agent</Badge> : undefined}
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
            />
          ))}
        </>
      )}
    </SettingsSection>
  );
}
