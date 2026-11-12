import { useQuery } from "@tanstack/react-query";
import { useParams } from "@tanstack/react-router";
import { useEffect } from "react";
import { orgsQuery, projectsQuery } from "@/api/queries";
import type { Org, Project } from "@/api/types";
import { useUi } from "./store";

/**
 * The org you're working in (§18.8): the one you picked, else your personal
 * org; following the project in the URL when it belongs to another.
 */
/** Remember the project on screen, for the pages outside any (the shell keeps it, sidebar or not). */
export function useTrackLastProject() {
  const { project } = useCurrent();
  const last = useUi((s) => s.lastProject);
  const setLastProject = useUi((s) => s.setLastProject);
  useEffect(() => {
    if (project && project.id !== last) setLastProject(project.id);
  }, [project, last, setLastProject]);
}

export function useCurrent(): { org?: Org; orgs: Org[]; project?: Project; projects: Project[] } {
  const orgs = useQuery(orgsQuery).data ?? [];
  const all = useQuery(projectsQuery).data ?? [];
  const { projectId } = useParams({ strict: false }) as { projectId?: string };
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
  return { org, orgs, project, projects: all.filter((p) => p.org_id === org?.id) };
}

/** The project the sidebar opens: the one on screen, else the one you were last in, else the first, so it doesn't change shape between pages. */
export function useSidebarProject(): Project | undefined {
  const { project, projects } = useCurrent();
  const last = useUi((s) => s.lastProject);
  return project ?? projects.find((p) => p.id === last) ?? projects[0];
}
