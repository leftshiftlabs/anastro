import { expect, test } from "vitest";
import { modeCommand, planBody, planFilename, planPreview, planTitle, progress, saveCommand, workspacePath } from "./plans";

const PLAN = "# Fix the flaky test!\n\n## Summary\n\nPin the clock.";

test("a plan's title, body and file name come from its first heading", () => {
  expect(planTitle(PLAN)).toBe("Fix the flaky test!");
  expect(planBody(PLAN)).toBe("## Summary\n\nPin the clock.");
  expect(planFilename(PLAN)).toBe("fix-the-flaky-test.md");
  expect(planTitle("no heading")).toBeNull();
  expect(planBody("text first\n# Title")).toBe("text first\n# Title");
  expect(planFilename("…")).toBe("plan.md");
});

test("a long plan's preview is its first lines with text, then ...", () => {
  const long = Array.from({ length: 30 }, (_, i) => `- step ${i}\n`).join("\n");
  const preview = planPreview(long, 3);
  expect(preview).toBe("- step 0\n\n- step 1\n\n- step 2\n\n...");
  expect(planPreview("a\nb")).toBe("a\nb");
});

test("/plan and /default alone switch the mode", () => {
  expect(modeCommand(" /plan ")).toBe("plan");
  expect(modeCommand("/default")).toBe("build");
  expect(modeCommand("/plan this")).toBeNull();
});

test("progress counts what's done and names the step in progress, else the next", () => {
  expect(
    progress([
      { step: "a", status: "completed" },
      { step: "b", status: "pending" },
      { step: "c", status: "in_progress" },
    ]),
  ).toEqual({ done: 1, total: 3, current: "c" });
  expect(progress([{ step: "a", status: "completed" }, { step: "b", status: "pending" }]).current).toBe("b");
  expect(progress([{ step: "a", status: "completed" }]).current).toBe("a");
});

test("a plan saves under the workspace, quoted, its text in base64", () => {
  expect(workspacePath("./docs/plan.md")).toBe("docs/plan.md");
  expect(workspacePath("/etc/passwd")).toBeNull();
  expect(workspacePath("a/../../b")).toBeNull();
  expect(workspacePath("docs/")).toBeNull();
  const cmd = saveCommand("it's/plan.md", "héllo\n");
  expect(cmd).toBe(`mkdir -p -- "$(dirname -- 'it'\\''s/plan.md')" && printf %s 'aMOpbGxvCg==' | base64 -d > 'it'\\''s/plan.md'`);
});
