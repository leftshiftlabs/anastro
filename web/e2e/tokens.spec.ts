import { expect, test } from "@playwright/test";
import { sql, welcomed } from "./stack";

test("make an API token in Settings, call the API with it, and revoke it", async ({ page, request }) => {
  const errors: string[] = [];
  page.on("pageerror", (e) => errors.push(e.message));
  await welcomed(page.context());

  // Signed in by a device's code (what `anastroctl account session approve` does).
  await page.goto("/");
  await expect(page).toHaveURL(/\/sign-in$/);
  const code = (await page.getByTestId("login-code").textContent())!.trim().replace("-", "");
  sql(
    `update auth.web_logins set approved_by = (select id from auth.users where name = 'admin'), ` +
      `approved_via = 'e2e', approved_at = now() where code = '${code}'`,
  );
  await expect(page).toHaveURL(/\/$/, { timeout: 10_000 });

  const nav = page.getByRole("complementary", { name: "Navigation" });
  await nav.getByRole("link", { name: "Settings" }).click();
  await page.getByRole("link", { name: "API tokens" }).click();
  await expect(page.getByText("No API tokens.")).toBeVisible();
  await page.getByRole("button", { name: "New token" }).click();
  const make = page.getByRole("dialog");
  await make.getByRole("textbox", { name: "Token name" }).fill("ci");
  await make.getByRole("combobox", { name: "Expires in" }).click();
  await page.getByRole("option", { name: "7 days" }).click();
  await make.getByRole("switch", { name: "Read-only" }).click();
  await make.getByRole("button", { name: "Create token" }).click();
  const token = (await page.getByTestId("new-token").textContent())!.trim();
  expect(token).toMatch(/^anastro_at_[0-9a-f]{96}$/);
  await expect(page.getByTestId("token-ci")).toContainText(token.slice(0, 19));
  // Only its hash is kept.
  expect(sql(`select count(*) from auth.api_tokens where name = 'ci'`)).toBe("1");
  expect(sql(`select count(*) from auth.api_tokens where encode(secret_hash, 'hex') like '%${token.slice(-16)}%'`)).toBe("0");

  // The token is the admin, for reading only.
  const bearer = { Authorization: `Bearer ${token}` };
  const me = await request.get("/v1/auth/whoami", { headers: bearer });
  expect(me.ok()).toBe(true);
  expect(await me.json()).toMatchObject({ kind: "user", name: "admin" });
  const write = await request.post("/v1/orgs", { headers: bearer, data: { name: "via-token" } });
  expect(write.status()).toBe(403);

  // Shown once: a reload lists it without the secret.
  await page.reload();
  await expect(page.getByTestId("token-ci")).toBeVisible();
  await expect(page.getByTestId("new-token")).toHaveCount(0);

  await page.getByTestId("token-ci").getByRole("button", { name: "Revoke" }).click();
  await page.getByRole("dialog", { name: "Revoke ci?" }).getByRole("button", { name: "Revoke" }).click();
  await expect(page.getByText("No API tokens.")).toBeVisible();
  expect((await request.get("/v1/auth/whoami", { headers: bearer })).status()).toBe(401);

  await nav.getByRole("button", { name: /Sign out/ }).click();
  await expect(page).toHaveURL(/\/sign-in$/);
  expect(errors).toEqual([]);
});
