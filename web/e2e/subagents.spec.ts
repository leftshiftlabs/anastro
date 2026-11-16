import { expect, test } from "@playwright/test";
import { at, signIn } from "./stack";

test("a sub-agent: hidden from the list, its parent highlighted, whose it is atop it, and back to its parent", async ({ page }) => {
  const errors: string[] = [];
  page.on("pageerror", (e) => errors.push(e.message));
  await signIn(page);
  const api = (method: string, path: string, body?: unknown) =>
    page.evaluate(
      async ([method, path, body]) => {
        const res = await fetch(path, { method, headers: { "content-type": "application/json" }, body: body ? JSON.stringify(body) : undefined });
        return { status: res.status, body: await res.json() };
      },
      [method, path, body] as const,
    );
  const org = (await api("POST", "/v1/orgs", { name: "agents" })).body.id;
  const project = (await api("POST", "/v1/projects", { org, name: "delegation" })).body.id;
  const created = (await api("POST", "/v1/threads", { project, title: "Plan the port" })).body;
  const parent = created.id ?? created.thread.id;
  const spawned = await api("POST", `/v1/threads/${parent}/subagents`, { task: "Port the parser to Go", model: "gpt-5-codex", machines: "none" });
  expect(spawned.status, JSON.stringify(spawned.body)).toBe(201);
  const child = spawned.body.thread.id;

  // The parent: listed, and its lineage names the sub-agent.
  await page.goto(at(page, `/projects/${project}/threads/${parent}`));
  const nav = page.getByRole("complementary", { name: "Navigation" });
  await expect(nav.getByRole("link", { name: /Plan the port/ })).toBeVisible();
  await expect(nav.getByRole("link", { name: /Port the parser to Go/ })).toHaveCount(0);
  await page.getByRole("button", { name: "Toggle thread details panel" }).click();
  const details = page.getByRole("dialog", { name: "Thread details" });
  await expect(details.getByText("Lineage")).toBeVisible();
  await details.getByRole("button", { name: /Port the parser to Go/ }).click();

  // The sub-agent: whose it is, and back.
  await expect(page).toHaveURL(new RegExp(`/threads/${child}$`));
  await expect(page.getByText("Subagent of · Plan the port")).toBeVisible();
  await expect(page.getByRole("button", { name: "Open parent thread: Plan the port" })).toBeVisible();
  await expect(nav.getByRole("link", { name: /Plan the port/ })).toHaveAttribute("aria-current", "page");
  if (process.env.E2E_SCREENSHOT) await page.screenshot({ path: process.env.E2E_SCREENSHOT });
  await page.getByRole("button", { name: /Open parent$/ }).click();
  await expect(page).toHaveURL(new RegExp(`/threads/${parent}$`));

  expect(errors).toEqual([]);
});
