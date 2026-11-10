import { expect, test } from "vitest";
import { explainPlacement, NO_WORKERS } from "./placement";

test("explains the scheduler's reasons in plain words", () => {
  expect(explainPlacement("no host is registered")).toBe(NO_WORKERS);
  expect(explainPlacement("no other host is registered")?.title).toBe("There's no other worker to move it to");
  expect(explainPlacement("no host is ready")?.title).toBe("No worker node is reachable");
  expect(explainPlacement("every ready host has a taint it doesn't tolerate (controlplane:trusted-only)")?.title).toBe(
    "The only workers are control-plane nodes",
  );
  expect(explainPlacement("every ready host has a taint it doesn't tolerate (draining:NoSchedule)")?.help.join(" ")).toMatch(
    /uncordon/,
  );
  expect(explainPlacement("no host has room for 8 CPUs, 16384 MiB of memory and 50 GiB of disk")?.help[0]).toBe(
    "Every worker is too full: it needs 8 CPUs, 16384 MiB of memory and 50 GiB of disk.",
  );
  expect(explainPlacement("guest agent didn't answer")).toBeUndefined();
  expect(explainPlacement(null)).toBeUndefined();
});
