// Why a machine has no host yet, in plain words (§2.3, §14.2). The reasons
// are the scheduler's (`crates/scheduler/src/place.rs`), kept in `Machine.error`.

export type Placement = {
  /** What went wrong, in a sentence. */
  title: string;
  /** What to do about it. */
  help: string[];
  /** Nothing can run any machine until a worker is added. */
  noWorkers?: boolean;
};

export const NO_WORKERS: Placement = {
  title: "This cluster has no worker nodes",
  help: [
    "Machines run only on nodes with the worker role. A node with roles = [\"controlplane\"] runs the API and database but no machines.",
    "Add the worker role to a node's config to make it run machines too: roles = [\"controlplane\", \"worker\"] makes a converged node, and roles = [\"worker\"] a dedicated one. A worker needs /dev/kvm.",
    "The machine waits as pending and starts by itself once a worker registers.",
  ],
  noWorkers: true,
};

/** A plain explanation of a scheduler reason, or undefined for any other error. */
export function explainPlacement(reason: string | null | undefined): Placement | undefined {
  if (!reason) return undefined;
  const r = reason.toLowerCase();
  if (r.includes("no host is registered") || r.includes("no other host is registered")) {
    return r.includes("other")
      ? {
          title: "There's no other worker to move it to",
          help: [
            "Its host is going away and the cluster has no other node with the worker role.",
            "Add the worker role to another node (roles = [\"controlplane\", \"worker\"] or [\"worker\"]; it needs /dev/kvm), or bring the host back.",
          ],
        }
      : NO_WORKERS;
  }
  if (r.includes("no host is ready"))
    return {
      title: "No worker node is reachable",
      help: [
        "Workers have registered, but none has sent a heartbeat lately: each is unreachable or lost.",
        "Check the worker nodes and their host agent in Fleet. The machine starts once one is back.",
      ],
    };
  if (r.includes("its host is gone"))
    return {
      title: "Its host is gone",
      help: ["The worker it was pinned to is no longer registered. Move it, or destroy it and make it again."],
    };
  if (r.includes("taint")) {
    const cp = r.includes("controlplane:trusted-only");
    const draining = r.includes("draining");
    return {
      title: cp && !draining ? "The only workers are control-plane nodes" : "No worker will take it",
      help: [
        ...(cp
          ? [
              "Converged nodes (control plane and worker on one node) take only machines that tolerate controlplane:trusted-only, so dedicated workers are preferred.",
              "Allow it to run on control-plane nodes when you create it, or add a dedicated worker (roles = [\"worker\"]).",
            ]
          : []),
        ...(draining ? ["Cordoned or draining hosts take no new machines: uncordon one in Fleet, or wait for the drain to end."] : []),
        `The scheduler said: ${reason}.`,
      ],
    };
  }
  if (r.includes("no host has room"))
    return {
      title: "No worker has room for it",
      help: [
        `Every worker is too full: ${reason.replace(/^no host has room for /i, "it needs ")}.`,
        "Ask for fewer CPUs or less memory or disk, spin down machines you aren't using, or add a worker.",
      ],
    };
  if (r.includes("take it live"))
    return {
      title: "It can't move while running",
      help: [`${reason.charAt(0).toUpperCase()}${reason.slice(1)}.`, "Spin it down and resume it to move it."],
    };
  return undefined;
}
