import { CircleAlert, ServerOff } from "lucide-react";
import type { Placement } from "@/lib/placement";
import { Alert, AlertDescription, AlertTitle } from "./ui/alert";

/** Why machines can't be placed, and what to do about it. */
export function PlacementNotice({ placement, className }: { placement: Placement; className?: string }) {
  return (
    <Alert variant="warning" controlAlignment="first-line" className={className} data-testid="placement">
      {placement.noWorkers ? <ServerOff /> : <CircleAlert />}
      <AlertTitle>{placement.title}</AlertTitle>
      <AlertDescription className="gap-1.5">
        {placement.help.map((p) => (
          <p key={p}>{p}</p>
        ))}
      </AlertDescription>
    </Alert>
  );
}
