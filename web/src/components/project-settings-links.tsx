import { Link } from "@tanstack/react-router";
import { ChevronRight, FolderCog } from "lucide-react";
import { SettingsEmpty, SettingsRow, SettingsSection } from "@/components/settings-layout";
import { useCurrent } from "@/lib/org";

/** Where an org page sends you for what each project sets for itself. */
export function ProjectSettingsLinks({ description }: { description: string }) {
  const { org, projects } = useCurrent();
  return (
    <SettingsSection title="Projects" icon={<FolderCog className="size-4 text-muted-foreground" />} description={description}>
      {projects.length === 0 ? (
        <SettingsEmpty>No projects in {org?.name ?? "this org"} yet.</SettingsEmpty>
      ) : (
        projects.map((p) => (
          <SettingsRow
            key={p.id}
            title={p.display_name}
            control={
              <Link
                to="/projects/$projectId/settings"
                params={{ projectId: p.id }}
                className="flex items-center gap-1 text-xs text-muted-foreground hover:text-foreground"
                aria-label={`${p.display_name} settings`}
              >
                Project settings <ChevronRight className="size-3.5" />
              </Link>
            }
          />
        ))
      )}
    </SettingsSection>
  );
}
