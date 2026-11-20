import { expect, test } from "@playwright/test";
import { at, signIn } from "./stack";

test("sign in through a device, make a project, a thread and a machine", async ({ page }) => {
  // React reports what its error boundaries catch on the console; failed requests are the API's to explain.
  const errors: string[] = [];
  page.on("console", (m) => {
    if (m.type() === "error" && !m.text().startsWith("Failed to load resource")) errors.push(m.text());
  });
  page.on("pageerror", (e) => errors.push(e.message));

  // Browsers sign in through a device: `anastroctl ui`, as the first admin (§18.2).
  await signIn(page, false);
  // A first sign-in, with no project yet, shows the Welcome page (§15.3).
  await expect(page).toHaveURL(/\/welcome$/, { timeout: 10_000 });
  await page.getByRole("button", { name: "Skip for now" }).click();
  await expect(page).toHaveURL(/\/$/);
  await expect(page.getByRole("button", { name: /Sign out/ })).toBeVisible();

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
  await page.goto(at(page, `/projects/${project}/threads/${created.body.id ?? created.body.thread?.id}`));
  await expect(page.getByRole("heading", { name: "Say hello" })).toBeVisible();
  await expect(page.getByRole("main").getByRole("listitem").getByText("Say hello", { exact: true }).first()).toBeVisible();
  await expect(page.getByText("No model provider is linked to this org, so the agent can't answer.", { exact: true })).toBeVisible({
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
  // The header counts the thread's machines and says what's starting.
  await expect(page.getByRole("status").filter({ hasText: "Starting scratch" })).toBeVisible();
  // Attaching it from outside the thread is a line in the thread's log, for the agent too (§14.5).
  const timeline = page.getByRole("main");
  await expect(timeline.getByText("admin attached scratch")).toBeVisible();

  // Detach it from its chip's menu, among the thread's machines: a line in the
  // log too. Then destroy it from Machines.
  await page.getByRole("main").getByRole("button", { name: "1 machine" }).click();
  const attached = page.getByRole("dialog", { name: "Attached machines" });
  await attached.getByRole("button", { name: /^scratch/ }).click();
  await page.getByRole("menuitem", { name: "Detach from thread" }).click();
  await expect(attached.getByRole("button", { name: /^scratch/ })).toBeHidden();
  await page.keyboard.press("Escape");
  // Machine changes with nothing between them fold into one line, which
  // opens to list them; a retried model call between them keeps them apart.
  const detached = timeline.getByText("admin detached scratch");
  const folded = timeline.getByRole("button", { name: /admin made \d+ machine changes/ });
  await expect(detached.or(folded)).toBeVisible();
  if (await folded.isVisible()) await folded.click();
  await expect(detached).toBeVisible();
  if (process.env.E2E_SCREENSHOT) await page.screenshot({ path: process.env.E2E_SCREENSHOT });
  await nav.locator('a[href="/machines"]').click();
  await row.getByRole("button", { name: /Destroy/ }).click();
  await page.getByRole("dialog", { name: "Destroy scratch?" }).getByRole("button", { name: "Destroy" }).click();
  await expect(row.getByRole("button", { name: /Destroy/ })).toBeHidden();

  // Signing out ends this browser's turn with the device: the UI says how to open it again.
  await nav.getByRole("button", { name: /Sign out/ }).click();
  // The proxy's Clear-Site-Data reloads the page, which then gets the proxy's
  // own signed-out page: either says how to open it again.
  await expect(page.getByText(/Open Anastro from your device|Signed out\. Open the link anastroctl ui printed/)).toBeVisible();
  expect(errors).toEqual([]);
});
