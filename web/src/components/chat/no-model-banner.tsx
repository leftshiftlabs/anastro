import { Link } from "@tanstack/react-router";
import { CircleAlertIcon } from "lucide-react";
import { Button } from "../ui/button";
import { ComposerBanner } from "./composer-banner";

/** Over the composer while the org has no model to answer with: where to link one (§17.2). */
export function NoModelBanner({ reason }: { reason: string }) {
  return (
    <ComposerBanner.Attachment>
      <ComposerBanner.Root variant="warning">
        <ComposerBanner.Row>
          <ComposerBanner.Icon>
            <CircleAlertIcon />
          </ComposerBanner.Icon>
          <ComposerBanner.Content>
            <span className="flex min-w-0 flex-col gap-0.5">
              <span className="font-medium text-warning-foreground">No model provider</span>
              <span className="text-xs text-muted-foreground">{reason}</span>
            </span>
          </ComposerBanner.Content>
          <ComposerBanner.Actions>
            <Button size="xs" variant="outline" render={<Link to="/settings/inference" />}>
              Link an account
            </Button>
          </ComposerBanner.Actions>
        </ComposerBanner.Row>
      </ComposerBanner.Root>
    </ComposerBanner.Attachment>
  );
}
