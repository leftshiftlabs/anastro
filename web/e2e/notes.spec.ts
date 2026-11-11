import { expect, test } from "@playwright/test";
import { sql, welcomed } from "./stack";

async function signIn(page: import("@playwright/test").Page) {
  await welcomed(page.context());
  await page.goto("/");
  const code = (await page.getByTestId("login-code").textContent())!.trim().replace("-", "");
  sql(
    `update auth.web_logins set approved_by = (select id from auth.users where name = 'admin'), ` +
      `approved_via = 'e2e', approved_at = now() where code = '${code}'`,
  );
  await expect(page).toHaveURL(/\/$/, { timeout: 10_000 });
}

test("a project's notes: written as in Apple Notes, saved as you type, shared, and never lost to a save made meanwhile", async ({
  page,
  browser,
}) => {
  const errors: string[] = [];
  page.on("pageerror", (e) => errors.push(e.message));
  await signIn(page);
  const org = await page.evaluate(async () => (await (await fetch("/v1/orgs", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ name: "notes" }) })).json()).id);
  const project = await page.evaluate(
    async (org) => (await (await fetch("/v1/projects", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ org, name: "plans" }) })).json()).id,
    org,
  );

  // From the project's page, the Notes surface.
  await page.goto(`/projects/${project}`);
  const panel = page.getByRole("complementary", { name: "Inspector" });
  if (!(await panel.isVisible())) await page.getByRole("button", { name: /Toggle right panel/ }).click();
  await panel.getByRole("button", { name: /Notes/ }).click();
  const editor = panel.getByRole("textbox", { name: "plans notes" });
  await expect(editor).toBeVisible();

  // Markdown-ish shortcuts, as you'd type them: a title, then a checklist.
  await editor.click();
  await page.keyboard.type("# Launch plan");
  await page.keyboard.press("Enter");
  await page.keyboard.type("[ ] write the docs");
  await page.keyboard.press("Enter");
  await page.keyboard.type("ship it");
  await expect(editor.locator("h1")).toHaveText("Launch plan");
  await expect(editor.locator('ul[data-type="taskList"] li')).toHaveCount(2);
  await expect(panel.getByText(/^Saved · admin/)).toBeVisible({ timeout: 10_000 });
  await editor.locator('ul[data-type="taskList"] li').first().getByRole("checkbox").check();
  await expect(panel.getByText("Saving…")).toBeHidden({ timeout: 10_000 });
  if (process.env.E2E_SCREENSHOT) await page.screenshot({ path: process.env.E2E_SCREENSHOT });

  // Shared: another browser sees them; a reload keeps them.
  const other = await browser.newContext();
  const page2 = await other.newPage();
  await signIn(page2);
  await page2.goto(`/projects/${project}`);
  const panel2 = page2.getByRole("complementary", { name: "Inspector" });
  if (!(await panel2.isVisible())) await page2.getByRole("button", { name: /Toggle right panel/ }).click();
  await panel2.getByRole("button", { name: /Notes/ }).click();
  const editor2 = panel2.getByRole("textbox", { name: "plans notes" });
  await expect(editor2.locator("h1")).toHaveText("Launch plan");
  await expect(editor2.locator('li[data-checked="true"] > div')).toHaveText("write the docs");

  // Both type at once: the second save is refused, and its writer chooses.
  const version = Number(sql(`select version from notes.project_notes`));
  await editor2.locator("li").last().click();
  await page2.keyboard.press("End");
  await page2.keyboard.type(" on friday");
  await expect.poll(() => Number(sql(`select version from notes.project_notes`)), { timeout: 10_000 }).toBe(version + 1);
  await editor.locator("h1").click();
  await page.keyboard.press("End");
  await page.keyboard.type("!");
  await expect(panel.getByRole("alert")).toContainText("admin saved these notes while you were writing.", { timeout: 10_000 });
  await panel.getByRole("button", { name: "Keep mine" }).click();
  await expect(panel.getByText(/^Saved · admin/)).toBeVisible({ timeout: 10_000 });
  await page.reload();
  await expect(page.getByRole("complementary", { name: "Inspector" }).getByRole("textbox", { name: "plans notes" }).locator("h1")).toHaveText("Launch plan!");
  await other.close();
  // Others count the sessions open: these end.
  sql("update auth.web_sessions set revoked_at = now() where revoked_at is null");
  expect(errors).toEqual([]);
});
