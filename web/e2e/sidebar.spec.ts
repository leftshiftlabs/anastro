import { expect, test } from "@playwright/test";
import { sql, welcomed } from "./stack";

test("a machine picked in the sidebar shows in the panel, and the sidebar keeps its project outside it", async ({ page }) => {
  await welcomed(page.context());
  await page.goto("/");
  const code = (await page.getByTestId("login-code").textContent())!.trim().replace("-", "");
  sql(
    `update auth.web_logins set approved_by = (select id from auth.users where name = 'admin'), ` +
      `approved_via = 'e2e', approved_at = now() where code = '${code}'`,
  );
  await expect(page).toHaveURL(/\/$/, { timeout: 10_000 });
  const api = (method: string, path: string, body?: unknown) =>
    page.evaluate(
      async ([method, path, body]) => {
        const res = await fetch(path, { method, headers: { "content-type": "application/json" }, body: body ? JSON.stringify(body) : undefined });
        return res.json();
      },
      [method, path, body] as const,
    );
  // An org of its own, so the personal one stays empty for the smoke test's Welcome page.
  const org = (await api("POST", "/v1/orgs", { name: "sidebar" })).id;
  const project = (await api("POST", "/v1/projects", { org, name: "sidebar" })).id;
  const created = await api("POST", "/v1/threads", { project, title: "t" });
  const thread = created.id ?? created.thread.id;
  await api("POST", "/v1/machines", { project, name: "go-dev", thread });
  await api("POST", "/v1/machines", { project, name: "loose" });
  const nav = page.getByRole("complementary", { name: "Navigation" });
  const panel = page.getByRole("complementary", { name: "Inspector" });

  // On a thread: its own machine, then one you pick, which stays as the app polls.
  await page.goto(`/projects/${project}/threads/${thread}`);
  await nav.getByRole("button", { name: /go-dev/ }).click();
  await expect(panel.getByRole("heading", { name: "go-dev" })).toBeVisible();
  await nav.getByRole("button", { name: /loose/ }).click();
  await expect(panel.getByRole("heading", { name: "loose" })).toBeVisible();
  await page.waitForTimeout(3_000);
  await expect(panel.getByRole("heading", { name: "loose" })).toBeVisible();

  // Machines, Fleet and Settings aren't in a project: the sidebar stays on this one.
  for (const to of ["/machines", "/fleet", "/settings"]) {
    await nav.locator(`a[href="${to}"]`).click();
    await expect(nav.getByRole("searchbox", { name: "Search threads" })).toBeVisible();
    await expect(nav.getByRole("button", { name: /loose/ })).toBeVisible();
  }
  // Others count the sessions open: these end.
  sql("update auth.web_sessions set revoked_at = now() where revoked_at is null");
});
