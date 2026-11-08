import { useMutation, useQueryClient } from "@tanstack/react-query";
import { notify } from "@/components/notices";
import { api, call, errorMessage } from "./client";
import type { Machine } from "./types";

export type MachineAction =
  | { kind: "spin-down" | "resume" | "detach" | "destroy"; machine: Machine }
  | { kind: "attach"; machine: Machine; thread: string; force?: boolean };

function run(a: MachineAction): Promise<Machine> {
  const path = { id: a.machine.id };
  switch (a.kind) {
    case "spin-down":
      return call(api.POST("/v1/machines/{id}/spin-down", { params: { path } }));
    case "resume":
      return call(api.POST("/v1/machines/{id}/resume", { params: { path } }));
    case "detach":
      return call(api.POST("/v1/machines/{id}/detach", { params: { path } }));
    case "destroy":
      return call(api.DELETE("/v1/machines/{id}", { params: { path } }));
    case "attach":
      return call(
        api.POST("/v1/machines/{id}/attach", { params: { path }, body: { thread: a.thread, force: a.force ?? false } }),
      );
  }
}

/** Spin down, resume, attach, detach and destroy, with the machine lists updated from the answer. */
export function useMachineAction() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: run,
    onSuccess: (m) => {
      qc.setQueryData(["machine", m.id], m);
      void qc.invalidateQueries({ queryKey: ["machines"] });
    },
    onError: (e, a) => notify(`${a.kind} ${a.machine.name}: ${errorMessage(e)}`),
  });
}
