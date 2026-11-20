// A project's settings: its members (§18.3), the GitHub repositories its
// machines can reach (§19.1), its secrets (§19.5–§19.7), machine tokens
// (§17.4) and machine defaults (§2.3). Org-wide setup stays in Settings.
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { FolderGit2, Plus, RotateCw, Trash2, Users } from "lucide-react";
import { useState } from "react";
import { ApiError, api, call, errorMessage } from "@/api/client";
import { availableReposQuery, membersQuery, orgsQuery, projectMembersQuery, projectReposQuery, whoamiQuery } from "@/api/queries";
import type { AvailableRepo, Org, Project, ProjectRole } from "@/api/types";
import { Confirm } from "@/components/confirm";
import { MachineDefaults } from "@/components/machine-defaults";
import { Choice, PageBody, PageHeader } from "@/components/page";
import { notify } from "@/components/notices";
import { SettingsEmpty, SettingsLoading, SettingsRow, SettingsSection } from "@/components/settings-layout";
import { ErrorAlert } from "@/components/error-alert";
import { TriggerList } from "@/components/triggers";
import { ProjectLinearTeams } from "./linear";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Combobox,
  ComboboxEmpty,
  ComboboxItem,
  ComboboxList,
  ComboboxPopup,
  ComboboxSearchInput,
  ComboboxTrigger,
  useComboboxFilter,
} from "@/components/ui/combobox";
import { Spinner } from "@/components/ui/spinner";
import { Switch } from "@/components/ui/switch";
import { ago } from "@/lib/format";
import { useOnePassword } from "@/lib/org";
import { MachineTokens } from "./inference";
import { ProjectSecrets } from "./secrets";
import { report } from "./settings";

const roles: readonly (readonly [ProjectRole, string])[] = [
  ["owner", "Owner"],
  ["editor", "Editor"],
  ["viewer", "Viewer"],
];

export function ProjectSettings({ project }: { project: Project }) {
  const org = useQuery(orgsQuery).data?.find((o) => o.id === project.org_id);
  const me = useQuery(whoamiQuery).data;
  const onePassword = useOnePassword();
  const members = useQuery(projectMembersQuery(project.id));
  const myId = me?.kind === "user" ? me.id : undefined;
  // An org's owners and admins own its projects.
  const owner = org?.role === "owner" || org?.role === "admin" || members.data?.some((m) => m.user_id === myId && m.role === "owner") === true;
  return (
    <>
      <PageHeader title="Project settings" context={project.display_name} />
      <PageBody>
        {!org ? (
          <SettingsSection title="Members">
            <SettingsLoading />
          </SettingsSection>
        ) : (
          <>
            <Members org={org} project={project} owner={owner} myId={myId} />
            <Boards project={project} owner={owner} />
            {project.boards && <Triggers project={project} canEdit={owner || members.data?.some((m) => m.user_id === myId && m.role === "editor") === true} />}
            <Repositories project={project} owner={owner} />
            {project.boards && <ProjectLinearTeams project={project} owner={owner} />}
            {onePassword && <ProjectSecrets org={org} project={project} />}
            <MachineTokens project={project} />
            <MachineDefaults project={project.id} canEdit={owner} />
          </>
        )}
      </PageBody>
    </>
  );
}

/** Boards on or off (docs/boards.md §2): owners choose, off by default. */
function Boards({ project, owner }: { project: Project; owner: boolean }) {
  const qc = useQueryClient();
  const set = useMutation({
    mutationFn: (boards: boolean) => call(api.PATCH("/v1/projects/{project}/settings", { params: { path: { project: project.id } }, body: { boards } })),
    onSuccess: (p) => {
      qc.setQueryData<Project[]>(["projects"], (list) => list?.map((x) => (x.id === p.id ? p : x)));
      void qc.invalidateQueries({ queryKey: ["projects"] });
    },
    onError: (e) => notify(`Failed to change boards: ${errorMessage(e)}`),
  });
  const on = set.isPending ? !!set.variables : !!project.boards;
  return (
    <SettingsSection title="Boards">
      <SettingsRow
        title="Boards"
        description={`Shared columns of cards for this project's work, with steps that hand cards to agents. Turned off, its boards are kept but hidden and still.${owner ? "" : " The project's owners turn them on."}`}
        control={<Switch aria-label="Boards" checked={on} disabled={!owner || set.isPending} onCheckedChange={(v) => set.mutate(v)} />}
      />
    </SettingsSection>
  );
}

/** Triggers (docs/board-automation.md §9): schedules, webhooks and GitHub events that do the project's work. */
function Triggers({ project, canEdit }: { project: Project; canEdit: boolean }) {
  return (
    <SettingsSection
      title="Triggers"
      description="Schedules, webhooks and GitHub events that make cards, message threads or run threads, as whoever made them."
    >
      <div className="px-3 py-3 sm:px-4">
        <TriggerList project={project.id} canEdit={canEdit} />
      </div>
    </SettingsSection>
  );
}

function Members({ org, project, owner, myId }: { org: Org; project: Project; owner: boolean; myId?: string }) {
  const qc = useQueryClient();
  const members = useQuery(projectMembersQuery(project.id));
  const orgMembers = useQuery({ ...membersQuery(org.id), enabled: owner });
  const key = projectMembersQuery(project.id).queryKey;
  const [adding, setAdding] = useState<string>("");
  const [role, setRole] = useState<ProjectRole>("editor");
  const set = useMutation({
    mutationFn: ({ user, role }: { user: string; role: ProjectRole }) =>
      call(api.PUT("/v1/projects/{project}/members/{user}", { params: { path: { project: project.id, user } }, body: { role } })),
    onSuccess: (list) => {
      qc.setQueryData(key, list);
      setAdding("");
    },
    onError: report("Changing the project's members"),
  });
  const remove = useMutation({
    mutationFn: (user: string) => call(api.DELETE("/v1/projects/{project}/members/{user}", { params: { path: { project: project.id, user } } })),
    onSuccess: () => void qc.invalidateQueries({ queryKey: key }),
    onError: report("Removing the member"),
  });
  const inProject = new Set(members.data?.map((m) => m.user_id));
  const addable = (orgMembers.data ?? []).filter((m) => !inProject.has(m.user_id));
  return (
    <SettingsSection
      title="Members"
      icon={<Users className="size-4 text-muted-foreground" />}
      description={`Owners manage the project; editors run threads and machines; viewers read. ${org.name}'s owners and admins own every project.`}
    >
      {members.isPending ? (
        <SettingsLoading />
      ) : members.isError ? (
        <SettingsEmpty>{errorMessage(members.error)}</SettingsEmpty>
      ) : (
        <>
          {members.data.length === 0 && <SettingsEmpty>No members yet.</SettingsEmpty>}
          {members.data.map((m) => {
            const self = m.user_id === myId;
            return (
              <SettingsRow
                key={m.user_id}
                data-testid={`project-member-${m.name}`}
                title={
                  <>
                    {m.name}
                    {self && <Badge variant="info">you</Badge>}
                  </>
                }
                description={`added ${ago(m.created_at)}`}
                control={
                  owner && !self ? (
                    <>
                      <Choice
                        label={`Role of ${m.name}`}
                        size="xs"
                        value={m.role as ProjectRole}
                        options={roles}
                        onChange={(role) => set.mutate({ user: m.user_id, role })}
                      />
                      <Confirm
                        title={`Remove ${m.name} from ${project.display_name}?`}
                        description="They lose access to its threads and machines, and the git tokens machines hold for them are revoked."
                        action="Remove"
                        onConfirm={() => remove.mutate(m.user_id)}
                        trigger={
                          <Button size="xs" variant="destructive-outline">
                            Remove
                          </Button>
                        }
                      />
                    </>
                  ) : (
                    <Badge variant="outline" className="capitalize">
                      {m.role}
                    </Badge>
                  )
                }
              />
            );
          })}
          {owner && addable.length > 0 && (
            <SettingsRow
              title="Add a member"
              description={`From ${org.name}'s members.`}
              control={
                <form
                  className="flex items-center gap-2"
                  onSubmit={(e) => {
                    e.preventDefault();
                    if (adding) set.mutate({ user: adding, role });
                  }}
                >
                  <Choice
                    label="Member to add"
                    size="xs"
                    value={adding}
                    options={[["", "Choose…"], ...addable.map((m) => [m.user_id, m.name] as const)]}
                    onChange={setAdding}
                  />
                  <Choice label="Role for the new member" size="xs" value={role} options={roles} onChange={(r: ProjectRole) => setRole(r)} />
                  <Button size="xs" type="submit" variant="outline" disabled={!adding || set.isPending}>
                    Add
                  </Button>
                </form>
              }
            />
          )}
        </>
      )}
    </SettingsSection>
  );
}

function Repositories({ project, owner }: { project: Project; owner: boolean }) {
  const qc = useQueryClient();
  const repos = useQuery(projectReposQuery(project.id));
  const key = projectReposQuery(project.id).queryKey;
  const [write, setWrite] = useState(true);
  const add = useMutation({
    mutationFn: (repo: string) => call(api.POST("/v1/projects/{project}/repos", { params: { path: { project: project.id } }, body: { repo, write } })),
    onSuccess: () => void qc.invalidateQueries({ queryKey: key }),
  });
  const remove = useMutation({
    mutationFn: (full: string) => {
      const [owner, name] = full.split("/");
      return call(api.DELETE("/v1/projects/{project}/repos/{owner}/{name}", { params: { path: { project: project.id, owner: owner!, name: name! } } }));
    },
    onSuccess: () => void qc.invalidateQueries({ queryKey: key }),
    onError: report("Removing the repository"),
  });
  const off = repos.error instanceof ApiError && (repos.error.status === 503 || repos.error.status === 409);
  return (
    <SettingsSection
      title="Repositories"
      icon={<FolderGit2 className="size-4 text-muted-foreground" />}
      description="What this project's machines can clone, and push to when it's read-write. Tokens are minted per repository and last at most an hour."
      headerAction={
        owner &&
        !off && (
          <div className="flex items-center gap-3">
            <label className="flex items-center gap-1.5 text-xs text-muted-foreground">
              <Switch size="sm" aria-label="Read-write" checked={write} onCheckedChange={setWrite} />
              Read-write
            </label>
            <RepoPicker project={project} have={new Set(repos.data?.map((r) => r.repo.toLowerCase()))} pending={add.isPending} onPick={(r) => add.mutate(r)} />
          </div>
        )
      }
    >
      {repos.isPending ? (
        <SettingsLoading rows={1} />
      ) : repos.isError ? (
        <SettingsEmpty>
          {errorMessage(repos.error)}
          {off && (
            <>
              {" "}
              <Link to="/settings/github" className="text-foreground underline underline-offset-2">
                Set up GitHub
              </Link>
            </>
          )}
        </SettingsEmpty>
      ) : repos.data.length === 0 ? (
        <SettingsEmpty>No repositories: its machines can't reach GitHub.</SettingsEmpty>
      ) : (
        repos.data.map((r) => (
            <SettingsRow
              key={r.repo}
              data-testid={`repo-${r.repo}`}
              title={<span className="font-mono">{r.repo}</span>}
              description={`added ${ago(r.added_at)}`}
              control={
                <>
                  <Badge variant={r.write ? "info" : "outline"} size="sm">
                    {r.write ? "Read-write" : "Read-only"}
                  </Badge>
                  {owner && (
                    <Confirm
                      title={`Remove ${r.repo} from ${project.display_name}?`}
                      description="Machines' next git requests for it fail, and the tokens they hold for it are revoked."
                      action="Remove"
                      onConfirm={() => remove.mutate(r.repo)}
                      trigger={
                        <Button size="icon-xs" variant="ghost-destructive" aria-label={`Remove ${r.repo}`}>
                          <Trash2 />
                        </Button>
                      }
                    />
                  )}
                </>
              }
            />
          ))
      )}
      {add.isError && (
        <div className="px-4 py-2">
          <ErrorAlert error={add.error} />
        </div>
      )}
    </SettingsSection>
  );
}

/** Repositories the org's installations cover, read from GitHub each time the picker opens. */
function RepoPicker({ project, have, pending, onPick }: { project: Project; have: Set<string>; pending: boolean; onPick(repo: string): void }) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const filter = useComboboxFilter();
  const available = useQuery({ ...availableReposQuery(project.id), enabled: open });
  const items = (available.data ?? []).filter((r) => !have.has(r.repo.toLowerCase()));
  const search = query.trim();
  const shown = search ? items.filter((r) => filter.contains(r, search, (i) => i.repo)) : items;
  return (
    <Combobox
      items={items}
      filteredItems={shown}
      autoHighlight
      itemToStringLabel={(r: AvailableRepo) => r.repo}
      isItemEqualToValue={(a: AvailableRepo, b: AvailableRepo) => a.repo === b.repo}
      open={open}
      onOpenChange={(o) => {
        setOpen(o);
        setQuery("");
      }}
      value={null}
      onValueChange={(r: AvailableRepo | null) => {
        if (!r) return;
        setOpen(false);
        onPick(r.repo);
      }}
    >
      <ComboboxTrigger render={<Button size="xs" variant="outline" disabled={pending} />} aria-label="Add repository">
        {pending ? <Spinner /> : <Plus />} Add repository
      </ComboboxTrigger>
      <ComboboxPopup align="end" className="w-80 overflow-hidden">
        <ComboboxSearchInput aria-label="Search repositories" placeholder="Search repositories..." value={query} onChange={(e) => setQuery(e.target.value)} />
        {available.isPending ? (
          <div className="flex items-center gap-2 px-3 py-3 text-xs text-muted-foreground">
            <Spinner /> Reading the org's installations…
          </div>
        ) : available.isError ? (
          <p className="px-3 py-3 text-xs text-muted-foreground">{errorMessage(available.error)}</p>
        ) : (
          <>
            <ComboboxEmpty>{items.length === 0 ? "Every repository the installations cover is added." : "No matching repositories."}</ComboboxEmpty>
            <ComboboxList>
              {(r: AvailableRepo) => (
                <ComboboxItem key={r.repo} value={r}>
                  <span className="min-w-0 flex-1 truncate font-mono text-sm">{r.repo}</span>
                  {!r.private && (
                    <Badge variant="outline" size="sm">
                      Public
                    </Badge>
                  )}
                </ComboboxItem>
              )}
            </ComboboxList>
          </>
        )}
        <div className="flex shrink-0 items-center justify-between gap-2 border-t border-border/70 px-3 py-1.5 text-xs text-muted-foreground">
          <Link to="/settings/github" className="text-foreground underline underline-offset-2">
            Manage installations
          </Link>
          <Button size="xs" variant="ghost" disabled={available.isFetching} onClick={() => void available.refetch()}>
            {available.isFetching ? <Spinner /> : <RotateCw />} Refresh
          </Button>
        </div>
      </ComboboxPopup>
    </Combobox>
  );
}
