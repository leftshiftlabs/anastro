import { expect, type Locator, type Page, test } from "@playwright/test";
import { sql, welcomed } from "./stack";

async function signIn(page: Page) {
  await welcomed(page.context());
  await page.goto("/");
  const code = (await page.getByTestId("login-code").textContent())!.trim().replace("-", "");
  sql(
    `update auth.web_logins set approved_by = (select id from auth.users where name = 'admin'), ` +
      `approved_via = 'e2e', approved_at = now() where code = '${code}'`,
  );
  await expect(page).toHaveURL(/\/$/, { timeout: 10_000 });
}

/** The text of each element `locator` finds, without others' cursors in it. */
function texts(locator: Locator) {
  return locator.evaluateAll((els) =>
    els.map((e) => {
      const c = e.cloneNode(true) as Element;
      for (const caret of c.querySelectorAll(".collaboration-carets__caret")) caret.remove();
      return c.textContent ?? "";
    }),
  );
}

async function openNotes(page: Page, project: string) {
  await page.goto(`/projects/${project}`);
  const panel = page.getByRole("complementary", { name: "Inspector" });
  if (!(await panel.isVisible())) await page.getByRole("button", { name: /Toggle right panel/ }).click();
  const editor = panel.getByRole("textbox", { name: "plans notes" });
  // The panel may come back on the Notes tab already (it's kept per browser).
  if (!(await editor.isVisible())) await panel.getByRole("button", { name: /Notes/ }).click();
  await expect(panel.getByTestId("notes-connection")).toHaveText(/^Live/, { timeout: 10_000 });
  await expect(editor).toHaveAttribute("contenteditable", "true");
  return { panel, editor };
}

test("a project's notes: written as in Apple Notes, edited live by two people at once, kept, and read by agents only when allowed", async ({
  page,
  browser,
}) => {
  const errors: string[] = [];
  page.on("pageerror", (e) => errors.push(e.message));
  await signIn(page);
  const post = (path: string, body: unknown) =>
    page.evaluate(
      async ([path, body]) => (await (await fetch(path, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) })).json()).id,
      [path, body] as const,
    );
  const org = await post("/v1/orgs", { name: "notes" });
  const project = await post("/v1/projects", { org, name: "plans" });

  // Two people (two browsers) with the notes open.
  const { panel, editor } = await openNotes(page, project);
  const other = await browser.newContext();
  const page2 = await other.newPage();
  await signIn(page2);
  const { editor: editor2 } = await openNotes(page2, project);
  await expect(panel.getByTestId("notes-connection")).toHaveText("Live · 2 here");

  // One writes a title and a checklist, as you'd type them; the other sees it as it's typed.
  await editor.click();
  await page.keyboard.type("# Launch plan");
  await page.keyboard.press("Enter");
  await page.keyboard.type("[ ] write the docs");
  await expect.poll(() => texts(editor2.locator("h1"))).toEqual(["Launch plan"]);
  await expect.poll(() => texts(editor2.locator('ul[data-type="taskList"] li > div'))).toEqual(["write the docs"]);
  // The other types at the same time, elsewhere: both edits stay, everywhere.
  await editor2.locator("h1").click();
  await page2.keyboard.press("End");
  await page2.keyboard.type(" v2");
  await page.keyboard.press("Enter");
  await page.keyboard.type("ship it");
  for (const e of [editor, editor2]) {
    await expect.poll(() => texts(e.locator("h1"))).toEqual(["Launch plan v2"]);
    await expect.poll(() => texts(e.locator('ul[data-type="taskList"] li > div'))).toEqual(["write the docs", "ship it"]);
  }
  // Each sees where the other is, by name.
  await expect(editor.locator(".collaboration-carets__label")).toHaveText("admin");
  if (process.env.E2E_SCREENSHOT) await page.screenshot({ path: process.env.E2E_SCREENSHOT });

  // Kept: after everyone leaves, a reload has it.
  await other.close();
  await page.reload();
  const { editor: again } = await openNotes(page, project);
  await expect(again.locator("h1")).toHaveText("Launch plan v2");
  await expect(again.locator('ul[data-type="taskList"] li > div')).toHaveText(["write the docs", "ship it"]);

  // Agents read them only once someone lets them, as Markdown.
  const read = () => page.evaluate(async (p) => (await fetch(`/v1/projects/${p}/notes`)).json(), project);
  expect((await read()).agent_access).toBe(false);
  const reopened = page.getByRole("complementary", { name: "Inspector" });
  await reopened.getByRole("switch", { name: "Agents can read these notes" }).click();
  await expect.poll(async () => (await read()).agent_access).toBe(true);
  expect((await read()).text).toBe("# Launch plan v2\n\n- [ ] write the docs\n- [ ] ship it\n");

  sql("update auth.web_sessions set revoked_at = now() where revoked_at is null");
  expect(errors).toEqual([]);
});
