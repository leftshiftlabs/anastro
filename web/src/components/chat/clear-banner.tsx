// T3 Code's fresh session banner (MIT; see THIRD_PARTY_NOTICES.md):
// freshSessionBannerItem, shown while `/clear` waits for the next message.
import { EraserIcon } from "lucide-react";
import { Button } from "../ui/button";
import { ComposerBanner } from "./composer-banner";

/** While a clear is pending (§14.13); keeping the current session withdraws it. */
export function ClearBanner({ onUndo, undoing = false }: { onUndo(): void; undoing?: boolean }) {
  return (
    <ComposerBanner.Attachment>
      <ComposerBanner.Root>
        <ComposerBanner.Row role="status">
          <ComposerBanner.Icon>
            <EraserIcon />
          </ComposerBanner.Icon>
          <ComposerBanner.Content>
            <span className="min-w-0 truncate">
              <span className="font-medium text-foreground/80">Your next message starts a fresh session</span>
              <span className="text-muted-foreground"> · The agent won't see earlier messages in this thread.</span>
            </span>
          </ComposerBanner.Content>
          <ComposerBanner.Actions>
            <Button size="xs" variant="ghost" disabled={undoing} onClick={onUndo}>
              Keep the current session
            </Button>
          </ComposerBanner.Actions>
        </ComposerBanner.Row>
      </ComposerBanner.Root>
    </ComposerBanner.Attachment>
  );
}
