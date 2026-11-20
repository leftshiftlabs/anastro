// The org's live stream (docs/board-automation.md §2), mounted once by the shell.
import { useQueryClient } from "@tanstack/react-query";
import { useEffect } from "react";
import { connect } from "@/lib/live";
import { useCurrent } from "@/lib/org";

export function LiveEvents() {
  const { org } = useCurrent();
  const qc = useQueryClient();
  const id = org?.id;
  useEffect(() => (id ? connect(qc, id) : undefined), [id, qc]);
  return null;
}
