import { CircleAlert } from "lucide-react";
import { errorMessage } from "@/api/client";
import { Alert, AlertDescription } from "./ui/alert";

/** A failed request inside a dialog, said as it is. */
export function ErrorAlert({ error }: { error: unknown }) {
  if (!error) return null;
  return (
    <Alert variant="error">
      <CircleAlert />
      <AlertDescription className="text-error-foreground">{errorMessage(error)}</AlertDescription>
    </Alert>
  );
}
