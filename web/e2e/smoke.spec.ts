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
  await expect(page).toHaveURL(/\/$/, { timeout: 10_000 });
  await expect(page.getByRole("button", { name: /Sign out/ })).toBeVisible();
  await expect(page.getByText("apid ok · db ok")).toBeVisible();

  // A project in the personal org.
  const nav = page.getByRole("complementary", { name: "Navigation" });
  await nav.getByRole("button", { name: /New project/ }).click();
  await nav.getByRole("textbox", { name: "Project name" }).fill("smoke");
  await nav.getByRole("textbox", { name: "Project name" }).press("Enter");
  await expect(page).toHaveURL(/\/projects\/[0-9a-f-]+$/);
  await expect(page.getByRole("heading", { name: /New thread/ })).toBeVisible();

  // A thread: the message reaches Pi's log and comes back over the event stream.
  const box = page.getByRole("textbox", { name: "Message" });
  await box.fill("Say hello");
  await box.press("ControlOrMeta+Enter");
  await expect(page).toHaveURL(/\/threads\/[0-9a-f-]+$/);
  await expect(page.getByRole("heading", { name: "Say hello" })).toBeVisible();
  await expect(page.getByRole("main").getByRole("listitem").getByText("Say hello", { exact: true })).toBeVisible();
  // No inference account is linked here: the model call fails, and is retried.
  await expect(page.getByText(/The model call failed, retrying|The last run ended without an answer/)).toBeVisible({
    timeout: 30_000,
  });
  await expect(nav.getByRole("link", { name: /Say hello/ })).toBeVisible();

  // A machine outside the thread. No host runs here, so it waits for one.
  await nav.getByRole("link", { name: /Machines/ }).click();
  await expect(page).toHaveURL(/\/machines\?project=/);
  await page.getByRole("button", { name: /New machine/ }).click();
  await page.getByRole("textbox", { name: "Machine name" }).fill("scratch");
  await page.getByRole("button", { name: "Create" }).click();
  const row = page.getByTestId("machine-scratch");
  await expect(row).toContainText("starting…");
  await expect(row).toContainText("admin");

  // Hand it to the thread; the thread's header shows its chip.
  await row.getByRole("button", { name: "Attach…" }).click();
  await row.getByRole("combobox").selectOption({ label: "Say hello" });
  await expect(row.getByRole("link")).toBeVisible();
  await row.getByRole("link").click();
  await expect(page.getByRole("button", { name: /scratch.*starting/ })).toBeVisible();
  await expect(page.getByText("starting scratch…")).toBeVisible();

  // Detach it, and destroy it from the inspector.
  const inspector = page.getByRole("complementary", { name: "Inspector" });
  await expect(inspector.getByText("scratch", { exact: true })).toBeVisible();
  await inspector.getByRole("button", { name: /Detach/ }).click();
  await expect(page.getByRole("button", { name: /scratch.*starting/ })).toBeHidden();
  page.once("dialog", (d) => void d.accept());
  await inspector.getByRole("button", { name: /Destroy/ }).click();
  await expect(inspector.getByRole("button", { name: /Destroy/ })).toBeHidden();

  // Settings list this browser's session; signing out ends it.
  await nav.getByRole("link", { name: "Settings" }).click();
  await expect(page.getByText("this browser")).toBeVisible();
  await nav.getByRole("button", { name: /Sign out/ }).click();
  await expect(page).toHaveURL(/\/sign-in$/);
  expect(sql("select count(*) from auth.web_sessions where revoked_at is null")).toBe("0");
  expect(errors).toEqual([]);
});
