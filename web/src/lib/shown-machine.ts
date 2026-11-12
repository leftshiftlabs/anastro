import { useQuery } from "@tanstack/react-query";
import { useEffect } from "react";
import { ApiError } from "@/api/client";
import { machineQuery } from "@/api/queries";
import { useUi } from "./store";

/**
 * The machine the panel shows outside a thread, as the browser remembers it.
 * One that's gone (destroyed and purged, or another cluster's: the browser
 * keeps this per origin, and `anastroctl ui` for each cluster is at
 * localhost) is forgotten, not asked for again.
 */
export function useShownMachine() {
  const id = useUi((s) => s.inspector.machine);
  const thread = useUi((s) => s.thread);
  const showMachine = useUi((s) => s.showMachine);
  const shown = useQuery({ ...machineQuery(id ?? ""), enabled: !!id });
  const gone = shown.error instanceof ApiError && shown.error.status === 404;
  useEffect(() => {
    if (gone && !thread && useUi.getState().inspector.machine === id) showMachine(undefined);
  }, [gone, thread, id, showMachine]);
  return { id, shown };
}
