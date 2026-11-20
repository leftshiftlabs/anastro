// Settings → Notifications → Boards (docs/board-automation.md §7): which
// board notices you hear, kept on the server so phones follow them too.
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, call, errorMessage } from "@/api/client";
import type { components } from "@/api/cluster";
import { notify } from "@/components/notices";
import { SettingsLoading, SettingsRow, SettingsSection } from "@/components/settings-layout";
import { Switch } from "@/components/ui/switch";

type Settings = components["schemas"]["BoardNoticeSettings"];
type Key = keyof Settings;

const ROWS: [Key, string, string][] = [
  ["review", "Reviews waiting on you", "A card waits at a gate that names you as an approver."],
  ["review_any", "Reviews any editor can do", "A card waits at a gate any of the project's editors may pass."],
  ["changes", "Changes requested", "Someone asked for changes on a card you moved into a gated column."],
  ["step", "Steps failing or blocked", "A card you moved in: its step's thread failed, or its agent said it's blocked."],
  ["trigger", "Triggers", "One of yours failed or keeps being skipped, or one of your project's turned itself off."],
  ["source", "Issue sources", "One of your board sources stopped syncing."],
];

export function BoardNoticeSettings() {
  const qc = useQueryClient();
  const key = ["board-notices", "settings"];
  const settings = useQuery({ queryKey: key, queryFn: () => call(api.GET("/v1/board-notices/settings")) });
  const set = useMutation({
    mutationFn: (change: Settings) => call(api.PATCH("/v1/board-notices/settings", { body: change })),
    onSuccess: (s) => qc.setQueryData(key, s),
    onError: (e) => notify(`Failed to change board notifications: ${errorMessage(e)}`),
  });
  return (
    <SettingsSection title="Boards" description="What you hear of boards, here and on your phones.">
      {!settings.data ? (
        <SettingsLoading />
      ) : (
        ROWS.map(([k, title, description]) => (
          <SettingsRow
            key={k}
            id={`board-notices-${k}`}
            title={title}
            description={description}
            control={<Switch aria-label={title} checked={!!settings.data[k]} disabled={set.isPending} onCheckedChange={(on) => set.mutate({ [k]: !!on })} />}
          />
        ))
      )}
    </SettingsSection>
  );
}
