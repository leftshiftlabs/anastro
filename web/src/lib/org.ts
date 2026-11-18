import { useQuery } from "@tanstack/react-query";
import { useLocation, useParams } from "@tanstack/react-router";
import { useEffect } from "react";
import { orgsQuery, projectsQuery, whoamiQuery } from "@/api/queries";
import type { Org, Project } from "@/api/types";
import { useUi } from "./store";

/**
 * The org you're working in (§18.8): the one you picked, else your personal
 * org; following the project in the URL when it belongs to another.
 */
/** Whether 1Password is on in this cluster (§19.4); off, secrets aren't shown. */
export function useOnePassword(): boolean {
  const me = useQuery(whoamiQuery).data;
  return me?.kind === "user" && me.onepassword === true;
}

/** Remember the project on screen, for the pages outside any (the shell keeps it, sidebar or not). */
export function useTrackLastProject() {
  const { project } = useCurrent();
  const last = useUi((s) => s.lastProject);
  const setLastProject = useUi((s) => s.setLastProject);
  useEffect(() => {
    if (project && project.id !== last) setLastProject(project.id);
  }, [project, last, setLastProject]);
}

export function useCurrent(): { org?: Org; orgs: Org[]; project?: Project; projects: Project[]; oneOffProject?: Project } {
  const orgs = useQuery(orgsQuery).data ?? [];
  const all = useQuery(projectsQuery).data ?? [];
  const me = useQuery(whoamiQuery).data;
  const { projectId } = useParams({ strict: false }) as { projectId?: string };
  const oneOff = useLocation({ select: (l) => l.pathname === "/one-off" });
  const picked = useUi((s) => s.org);
  const setOrg = useUi((s) => s.setOrg);
  const project = all.find((p) => p.id === projectId);
  const org =
    orgs.find((o) => o.id === project?.org_id) ??
    orgs.find((o) => o.id === picked) ??
    orgs.find((o) => o.personal) ??
    orgs[0];
  useEffect(() => {
    if (org && org.id !== picked) setOrg(org.id);
  }, [org, picked, setOrg]);
  const oneOffProject = all.find((p) => p.org_id === org?.id && me?.kind === "user" && p.one_off_for === me.id);
  return {
    org, orgs, project: project ?? (oneOff ? oneOffProject : undefined),
    projects: all.filter((p) => p.org_id === org?.id && !p.one_off_for),
    oneOffProject,
  };
}

/** The project the sidebar opens: the one on screen, else the one you were last in, else the first, so it doesn't change shape between pages. */
export function useSidebarProject(): Project | undefined {
  const { project, projects, oneOffProject } = useCurrent();
  const oneOff = useLocation({ select: (l) => l.pathname === "/one-off" });
  const last = useUi((s) => s.lastProject);
  if (oneOff) return oneOffProject;
  return project ?? [...projects, ...(oneOffProject ? [oneOffProject] : [])].find((p) => p.id === last) ?? projects[0] ?? oneOffProject;
}
