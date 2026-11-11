import { expect, test } from "@playwright/test";
import { sql } from "./stack";

test("sign in, make a project, a thread and a machine", async ({ page }) => {
  // React reports what its error boundaries catch on the console; failed requests are the API's to explain.
  const errors: string[] = [];
  page.on("console", (m) => {
    if (m.type() === "error" && !m.text().startsWith("Failed to load resource")) errors.push(m.text());
  });
  page.on("pageerror", (e) => errors.push(e.message));

  // Signed out, the UI asks a device to approve this browser (§18.2).
  await page.goto("/");
  await expect(page).toHaveURL(/\/sign-in$/);
  const code = (await page.getByTestId("login-code").textContent())!.trim();
  expect(code).toMatch(/^[0-9A-Z]{3}-[0-9A-Z]{3}$/);
  const pending = sql(`select name from auth.web_logins where code = '${code.replace("-", "")}'`);
  expect(pending).toMatch(/ on /);
  // What `anastroctl sessions approve` does, from the first admin's device.
  sql(
    `update auth.web_logins set approved_by = (select id from auth.users where name = 'admin'), ` +
      `approved_via = 'e2e', approved_at = now() where code = '${code.replace("-", "")}'`,
  );
  // A first sign-in shows the Welcome page (§15.3); with no project yet it's skipped.
  await expect(page).toHaveURL(/\/welcome$/, { timeout: 10_000 });
  await page.getByRole("button", { name: "Skip for now" }).click();
  await expect(page).toHaveURL(/\/$/);
  await expect(page.getByRole("button", { name: /Sign out/ })).toBeVisible();
  await expect(page.getByText("apid ok · db ok")).toBeVisible();

  // A project in the personal org.
  const nav = page.getByRole("complementary", { name: "Navigation" });
  await nav.getByRole("button", { name: /New project/ }).click();
  const add = page.getByRole("dialog", { name: "Add project" });
  await add.getByRole("textbox", { name: "Project name" }).fill("smoke");
  await add.getByRole("textbox", { name: "Project name" }).press("Enter");
  await expect(page).toHaveURL(/\/projects\/[0-9a-f-]+$/);
  await expect(page.getByRole("heading", { name: /New thread/ })).toBeVisible();

  // A thread: the message reaches Pi's log and comes back over the event stream. No inference account is
  // linked here, so the composer won't send; the API takes it, as the UI's session.
  const project = /\/projects\/([0-9a-f-]+)$/.exec(page.url())![1];
  const created = await page.evaluate(async (project) => {
    const res = await fetch("/v1/threads", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ project, title: "Say hello", message: "Say hello" }),
    });
    return { status: res.status, body: await res.json() };
  }, project);
  expect(created.status, JSON.stringify(created.body)).toBeLessThan(300);
  await page.goto(`/projects/${project}/threads/${created.body.id ?? created.body.thread?.id}`);
  await expect(page.getByRole("heading", { name: "Say hello" })).toBeVisible();
  await expect(page.getByRole("main").getByRole("listitem").getByText("Say hello", { exact: true }).first()).toBeVisible();
  await expect(page.getByText(/The model call failed, retrying|The last run ended without an answer/)).toBeVisible({
    timeout: 30_000,
  });
  await expect(nav.getByRole("link", { name: /Say hello/ })).toBeVisible();

  // A machine outside the thread. No host runs here, so it waits for one.
  await nav.getByRole("link", { name: "Machines", exact: true }).click();
  await expect(page).toHaveURL(/\/machines/);
  await page.getByRole("button", { name: /New machine/ }).click();
  const form = page.getByRole("dialog", { name: "New machine" });
  await form.getByRole("textbox", { name: "Name" }).fill("scratch");
  await form.getByRole("button", { name: /Create machine/ }).click();
  await page.getByRole("dialog").getByRole("button", { name: "Done" }).click();
  const row = page.getByTestId("machine-scratch");
  await expect(row).toContainText(/starting|pending/);
  await expect(row).toContainText("admin");

  // Hand it to the thread; the thread's header shows its chip.
  await row.getByRole("button", { name: "Attach…" }).click();
  await page.getByRole("combobox", { name: "Attach scratch to a thread" }).click();
  await page.getByRole("option", { name: "Say hello" }).click();
  await expect(row.getByRole("link")).toBeVisible();
  await row.getByRole("link").click();
  await expect(page.getByRole("button", { name: /scratch.*starting/ })).toBeVisible();
  await expect(page.getByText("starting scratch…")).toBeVisible();
  // Attaching it from outside the thread is a line in the thread's log, for the agent too (§14.5).
  const timeline = page.getByRole("main");
  await expect(timeline.getByText("admin attached scratch")).toBeVisible();

  // Detach it from its chip's menu: a line in the log too. Then destroy it from Machines.
  await page.getByRole("button", { name: /scratch.*starting/ }).click();
  await page.getByRole("menuitem", { name: "Detach from thread" }).click();
  await expect(page.getByRole("button", { name: /scratch.*starting/ })).toBeHidden();
  await expect(timeline.getByText("admin detached scratch")).toBeVisible();
  if (process.env.E2E_SCREENSHOT) await page.screenshot({ path: process.env.E2E_SCREENSHOT });
  await nav.locator('a[href="/machines"]').click();
  await row.getByRole("button", { name: /Destroy/ }).click();
  await page.getByRole("dialog", { name: "Destroy scratch?" }).getByRole("button", { name: "Destroy" }).click();
  await expect(row.getByRole("button", { name: /Destroy/ })).toBeHidden();

  // Settings list this browser's session; signing out ends it.
  await nav.getByRole("link", { name: "Settings" }).click();
  await page.getByRole("link", { name: "Devices & sessions" }).click();
  await expect(page.getByText("this browser")).toBeVisible();
  // Other specs' sessions may be open in the same database: this one ends.
  const open = () => Number(sql("select count(*) from auth.web_sessions where revoked_at is null"));
  const before = open();
  await nav.getByRole("button", { name: /Sign out/ }).click();
  await expect(page).toHaveURL(/\/sign-in$/);
  expect(open()).toBe(before - 1);
  expect(errors).toEqual([]);
});
