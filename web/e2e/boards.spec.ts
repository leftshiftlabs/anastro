import { execFileSync } from "node:child_process";
import { expect, type Page, test } from "@playwright/test";
import { anastroctl, at, signIn } from "./stack";

/** `anastroctl` as the first admin's device, against the stack. */
function ctl(...args: string[]): string {
  return execFileSync(anastroctl, ["--anastroconfig", process.env.E2E_CLIENT_FILE!, ...args], { encoding: "utf8" });
}

async function post(page: Page, path: string, body: unknown) {
  return page.evaluate(
    async ([path, body]) => (await (await fetch(path, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) })).json()).id,
    [path, body] as const,
  );
}

test("a board: made from a project's menu, drafts added and dragged, the CLI sees and moves them, and a phone swipes its columns", async ({ page }) => {
  const errors: string[] = [];
  page.on("pageerror", (e) => errors.push(e.message));
  await signIn(page);
  const org = await post(page, "/v1/orgs", { name: "boards" });
  const project = await post(page, "/v1/projects", { org, name: "web" });

  // Off by default: no New board until an owner turns boards on.
  await page.goto(at(page, `/projects/${project}`));
  await page.getByRole("button", { name: "web actions" }).click();
  await expect(page.getByRole("menuitem", { name: "Project settings" })).toBeVisible();
  await expect(page.getByRole("menuitem", { name: "New board" })).toHaveCount(0);
  await page.keyboard.press("Escape");
  expect(ctl("project", "boards", "-p", project)).toContain("boards are off for web");
  expect(() => ctl("board", "-p", project, "list")).toThrow(/anastroctl project boards on/);
  expect(ctl("project", "boards", "-p", project, "on")).toContain("boards are on for web");
  await page.reload();

  // New board, from the project's menu in the sidebar.
  await page.getByRole("button", { name: "web actions" }).click();
  await page.getByRole("menuitem", { name: "New board" }).click();
  await page.getByRole("textbox", { name: "Board name" }).fill("Release");
  await page.getByRole("button", { name: "Create board" }).click();
  await expect(page.getByRole("heading", { name: "Release" })).toBeVisible();
  await expect(page.getByRole("list", { name: "web boards" }).getByRole("link", { name: /Release/ })).toBeVisible();
  const columns = page.getByRole("list", { name: "Columns" });
  const lanes = columns.locator(":scope > section");
  await expect(lanes).toHaveCount(4);
  // Room for the columns: the inspector closed.
  if (await page.getByRole("complementary", { name: "Inspector" }).isVisible()) await page.getByRole("button", { name: /Toggle right panel/ }).click();

  // Drafts, added from the top bar.
  for (const title of ["Dark mode", "Fix the flaky test", "Write the docs"]) {
    await page.getByRole("button", { name: "Add card" }).click();
    await page.getByRole("textbox", { name: "Title" }).fill(title);
    await page.getByRole("textbox", { name: "Description" }).fill(`About ${title.toLowerCase()}.`);
    await page.getByRole("dialog").getByRole("button", { name: "Add card" }).click();
    await expect(page.getByRole("article", { name: title })).toBeVisible();
  }
  const backlog = columns.getByRole("listitem", { name: "Backlog" });
  await expect(backlog.getByRole("article")).toHaveCount(3);

  // Dragged into In progress.
  const inProgress = columns.getByRole("listitem", { name: "In progress" });
  const card = page.getByRole("article", { name: "Dark mode" });
  const from = (await card.boundingBox())!;
  const to = (await inProgress.boundingBox())!;
  await page.mouse.move(from.x + from.width / 2, from.y + from.height / 2);
  await page.mouse.down();
  await page.mouse.move(from.x + from.width / 2 + 20, from.y + from.height / 2, { steps: 4 });
  await page.mouse.move(to.x + to.width / 2, to.y + 80, { steps: 12 });
  await page.mouse.up();
  await expect(inProgress.getByRole("article", { name: "Dark mode" })).toBeVisible();
  await page.reload();
  await expect(columns.getByRole("listitem", { name: "In progress" }).getByRole("article", { name: "Dark mode" })).toBeVisible();
  await page.screenshot({ path: "test-results/board-desktop.png" });

  // Live: the org's stream is open, so the board doesn't poll.
  await expect(page.getByRole("status", { name: "Not live" })).toHaveCount(0);

  // The CLI sees the same board, and moves a card the page then shows moved, live.
  const shown = ctl("board", "-p", project, "show", "Release");
  expect(shown).toMatch(/In progress \(1\)\n {2}\w{8} {2}Dark mode {2}\(draft\)/);
  ctl("board", "-p", project, "card", "move", "Release", "Write the docs", "review");
  await expect(columns.getByRole("listitem", { name: "Review" }).getByRole("article", { name: "Write the docs" })).toBeVisible({ timeout: 3_000 });
  ctl("board", "-p", project, "column", "add", "Release", "QA", "--position", "3");
  await expect(lanes).toHaveCount(5, { timeout: 3_000 });

  // A phone: one column a screen, a row of their names to jump between them.
  await page.setViewportSize({ width: 390, height: 844 });
  const tabs = page.getByRole("navigation", { name: "Jump to column" });
  await expect(tabs).toBeVisible();
  await page.screenshot({ path: "test-results/board-phone.png" });
  await tabs.getByRole("button", { name: /Review/ }).click();
  await expect(columns.getByRole("listitem", { name: "Review" })).toBeInViewport({ ratio: 0.95 });
  // The smooth scroll settles on the column.
  await expect.poll(() => columns.getByRole("listitem", { name: "Review" }).evaluate((e) => Math.round(e.getBoundingClientRect().left))).toBe(0);
  await page.screenshot({ path: "test-results/board-phone-review.png" });

  expect(errors).toEqual([]);
});

test("a trigger makes a card that its column's gate holds, until an owner forces it on", async ({ page }) => {
  const errors: string[] = [];
  page.on("pageerror", (e) => errors.push(e.message));
  await signIn(page);
  const org = await post(page, "/v1/orgs", { name: "triggers" });
  const project = await post(page, "/v1/projects", { org, name: "ops" });
  ctl("project", "boards", "-p", project, "on");
  ctl("board", "-p", project, "create", "Ops");
  ctl("board", "-p", project, "column", "gate", "Ops", "Review");

  // Made, then fired by hand: a card in Review, waiting for its review.
  const made = ctl("trigger", "-p", project, "create", "nightly", "--schedule", "0 9 * * 1-5", "--tz", "UTC", "--card", "Ops/Review", "--title", "Nightly check {{trigger.name}}");
  expect(made).toMatch(/nightly {2}schedule 0 9 \* \* 1-5 \(UTC\) → card on Ops\/Review: Nightly check/);
  expect(ctl("trigger", "-p", project, "run", "nightly")).toMatch(/manual {2}started {2}card /);
  const boards = JSON.parse(ctl("board", "-p", project, "list", "--json")) as { id: string }[];
  await page.goto(at(page, `/projects/${project}/boards/${boards[0]!.id}`));
  const columns = page.getByRole("list", { name: "Columns" });
  const review = columns.getByRole("listitem", { name: "Review" });
  const card = review.getByRole("article", { name: "Nightly check nightly" });
  await expect(card).toBeVisible();
  await expect(card).toContainText("Review 0/1");

  // The gate holds it; an owner forces it on, recorded, and the page shows it moved, live.
  expect(() => ctl("board", "-p", project, "card", "move", "Ops", "Nightly check nightly", "done")).toThrow(/holds its cards until they.re approved/);
  ctl("board", "-p", project, "card", "move", "Ops", "Nightly check nightly", "done", "--force");
  await expect(columns.getByRole("listitem", { name: "Done" }).getByRole("article", { name: "Nightly check nightly" })).toBeVisible({ timeout: 3_000 });

  // The board's menu lists the trigger, with its runs.
  await page.getByRole("button", { name: "Board actions" }).click();
  await page.getByRole("menuitem", { name: "Triggers" }).click();
  const nightly = page.getByRole("dialog", { name: "Triggers" }).getByRole("listitem", { name: "nightly" });
  await expect(nightly).toContainText("cron 0 9 * * 1-5 (UTC) → a card on Ops in Review");
  await nightly.getByRole("button", { name: "Runs" }).click();
  await expect(nightly.getByRole("list", { name: "nightly runs" })).toContainText("started");
  await page.screenshot({ path: "test-results/board-triggers.png" });

  expect(errors).toEqual([]);
});

test("workflow events persist through the editor and can be reset from the CLI", async ({ page }) => {
  const errors: string[] = [];
  page.on("pageerror", (e) => errors.push(e.message));
  await signIn(page);
  const org = await post(page, "/v1/orgs", { name: "workflows" });
  const project = await post(page, "/v1/projects", { org, name: "workflow-ui" });
  ctl("project", "boards", "-p", project, "on");
  ctl("board", "-p", project, "create", "Workflow");
  const boards = JSON.parse(ctl("board", "-p", project, "list", "--json")) as { id: string }[];
  await page.goto(at(page, `/projects/${project}/boards/${boards[0]!.id}`));
  await page.getByRole("button", { name: "Review actions" }).click();
  await page.getByRole("menuitem", { name: "Add step" }).click();
  await page.getByRole("checkbox", { name: "Configure workflow events" }).check();
  await page.getByRole("group", { name: "When a message is sent" }).getByRole("button", { name: "Add action" }).click();
  await page.getByRole("combobox", { name: "When a message is sent action 1" }).selectOption("move_to_previous");
  await page.getByRole("group", { name: "When a card leaves" }).getByRole("button", { name: "Add action" }).click();
  await page.getByRole("button", { name: "Save step" }).click();
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await page.reload();
  await page.getByRole("button", { name: "Review actions" }).click();
  await page.getByRole("menuitem", { name: "Edit step" }).click();
  await expect(page.getByRole("checkbox", { name: "Configure workflow events" })).toBeChecked();
  await expect(page.getByRole("combobox", { name: "When a message is sent action 1" })).toHaveValue("move_to_previous");
  await expect(page.getByRole("combobox", { name: "When a card leaves action 1" })).toHaveValue("disable_plan_mode");
  await page.screenshot({ path: "test-results/board-workflow-events.png" });
  await page.getByRole("button", { name: "Cancel", exact: true }).click();
  ctl("board", "-p", project, "column", "events", "Workflow", "Review", "--off");
  await page.reload();
  await page.getByRole("button", { name: "Review actions" }).click();
  await page.getByRole("menuitem", { name: "Add step" }).click();
  await expect(page.getByRole("checkbox", { name: "Configure workflow events" })).not.toBeChecked();
  expect(errors).toEqual([]);
});
