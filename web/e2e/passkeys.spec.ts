import { expect, test } from "@playwright/test";
import { sql, UI, UI_HOST, welcomed } from "./stack";

const RP_ID = UI_HOST;

test("register a passkey, confirm it's you with it, sign in with it, and invite someone", async ({ page, browser }) => {
  const errors: string[] = [];
  page.on("pageerror", (e) => errors.push(e.message));
  await welcomed(page.context());

  // A platform authenticator that holds discoverable credentials and verifies the user.
  const cdp = await page.context().newCDPSession(page);
  await cdp.send("WebAuthn.enable");
  await cdp.send("WebAuthn.addVirtualAuthenticator", {
    options: {
      protocol: "ctap2",
      transport: "internal",
      hasResidentKey: true,
      hasUserVerification: true,
      isUserVerified: true,
      automaticPresenceSimulation: true,
    },
  });

  // Signed in by a device's code (what `anastroctl account session approve` does).
  await page.goto(`${UI}/`);
  await expect(page).toHaveURL(/\/sign-in$/);
  await expect(page.getByRole("button", { name: /Sign in with a passkey/ })).toBeVisible();
  const code = (await page.getByTestId("login-code").textContent())!.trim().replace("-", "");
  sql(
    `update auth.web_logins set approved_by = (select id from auth.users where name = 'admin'), ` +
      `approved_via = 'e2e', approved_at = now() where code = '${code}'`,
  );
  await expect(page).toHaveURL(`${UI}/`, { timeout: 10_000 });

  // A passkey, from Settings → Account.
  const nav = page.getByRole("complementary", { name: "Navigation" });
  await nav.getByRole("link", { name: "Settings" }).click();
  await page.getByRole("textbox", { name: "Passkey name" }).fill("Virtual key");
  await page.getByRole("button", { name: "Add a passkey" }).click();
  await expect(page.getByTestId("passkey-Virtual key")).toContainText(RP_ID);
  expect(sql("select count(*) from auth.passkeys")).toBe("1");
  expect(sql("select distinct rp_id from auth.passkeys")).toBe(RP_ID);

  // Minutes later, approving another browser wants a fresh sign-in: the
  // passkey confirms it, and the approval goes through.
  const login = await page.evaluate(async () =>
    (
      await fetch("/v1/auth/web-logins", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ name: "Firefox on e2e" }),
      })
    ).json(),
  );
  sql("update auth.web_sessions set auth_at = now() - interval '10 minutes' where revoked_at is null");
  await page.getByRole("link", { name: "Devices & sessions" }).click();
  await page.getByRole("textbox", { name: "Code" }).fill(login.code);
  await page.getByRole("button", { name: "Approve browser" }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("Confirm it's you");
  await dialog.getByRole("button", { name: /Use a passkey/ }).click();
  await expect(dialog).toContainText("Confirmed");
  await dialog.getByRole("button", { name: "OK" }).click();
  await page.getByRole("button", { name: "Approve browser" }).click();
  await expect(page.getByText("Approved browser Firefox on e2e.")).toBeVisible();
  expect(sql("select auth_method from auth.web_sessions where revoked_at is null and name like 'Chrome%'")).toBe(
    "passkey",
  );

  // Signed out, the passkey alone signs back in at the configured HTTPS UI.
  expect((await page.context().cookies(UI)).some((cookie) => cookie.name === "anastro_session")).toBe(true);
  await nav.getByRole("button", { name: /Sign out/ }).click();
  await expect(page).toHaveURL(/\/sign-in$/);
  expect((await page.context().cookies(UI)).some((cookie) => cookie.name === "anastro_session")).toBe(false);
  await page.getByRole("button", { name: /Sign in with a passkey/ }).click();
  await expect(page).toHaveURL(`${UI}/`, { timeout: 10_000 });
  await expect(nav.getByRole("button", { name: /Sign out/ })).toBeVisible();
  expect(
    sql("select approved_by from auth.web_sessions where revoked_at is null and approved_by like 'passkey:%'"),
  ).toBe("passkey:Virtual key");

  // Fresh from a passkey, invite someone to a shared org; they accept in
  // another browser with a passkey of their own.
  await nav.getByRole("button", { name: /^Org: / }).click();
  await page.getByRole("menuitem", { name: "New org" }).click();
  await page.getByRole("dialog").getByRole("textbox", { name: "Org name" }).fill("acme");
  await page.getByRole("dialog").getByRole("button", { name: "Create org" }).click();
  await expect(nav.getByRole("button", { name: "Org: acme" })).toBeVisible();
  await nav.getByRole("link", { name: "Settings" }).click();
  await page.getByRole("link", { name: "Members" }).click();
  await page.getByRole("button", { name: "Invite", exact: true }).click();
  const invite = page.getByRole("dialog");
  await invite.getByRole("textbox", { name: "Email" }).fill("dana@example.com");
  await invite.getByRole("button", { name: "Create invite" }).click();
  const link = (await invite.getByTestId("invite-link").textContent())!.trim();
  expect(link).toMatch(new RegExp(`^${UI}/enroll#anastro_en_`));
  await page.keyboard.press("Escape");

  const other = await browser.newContext();
  await welcomed(other);
  const dana = await other.newPage();
  const cdp2 = await other.newCDPSession(dana);
  await cdp2.send("WebAuthn.enable");
  await cdp2.send("WebAuthn.addVirtualAuthenticator", {
    options: {
      protocol: "ctap2",
      transport: "internal",
      hasResidentKey: true,
      hasUserVerification: true,
      isUserVerified: true,
      automaticPresenceSimulation: true,
    },
  });
  await dana.goto(link);
  await expect(dana.getByRole("heading", { name: "Join acme" })).toBeVisible();
  await dana.getByRole("textbox", { name: "Your name" }).fill("Dana");
  await dana.getByRole("button", { name: /Create a passkey/ }).click();
  await expect(dana).toHaveURL(`${UI}/`, { timeout: 10_000 });
  await expect(dana.getByRole("complementary", { name: "Navigation" }).getByRole("button", { name: /Sign out/ })).toBeVisible();
  expect(sql("select o.name from auth.org_members m join auth.orgs o on o.id = m.org_id join auth.users u on u.id = m.user_id where u.name = 'Dana' and o.personal_of is null")).toBe("acme");
  await other.close();

  await nav.getByRole("button", { name: /Sign out/ }).click();
  await expect(page).toHaveURL(/\/sign-in$/);
  sql("update auth.web_sessions set revoked_at = now() where revoked_at is null");
  expect(errors).toEqual([]);
});
