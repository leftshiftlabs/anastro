import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { OpConnection, ProjectSecrets, SecretSave } from "@/api/types";
import { useUi } from "@/lib/store";
import { acme, api, type Call, choose, fakeApi, ios, me, problem, renderApp, signedIn } from "@/test/fake-api";

beforeEach(() => useUi.setState({ org: "o2" }));
afterEach(() => vi.unstubAllGlobals());

function connection(over: Partial<OpConnection> = {}): OpConnection {
  return {
    id: "c1",
    org: "o2",
    label: "1Password",
    vaults: [
      { id: "v1", name: "Anastro – acme", enabled: true },
      { id: "v2", name: "Shared", enabled: false },
    ],
    write_vault: "v1",
    status: "active",
    created_at: "2026-01-01T00:00:00Z",
    ...over,
  };
}

const secrets: ProjectSecrets = {
  bindings: [
    {
      name: "STRIPE_KEY",
      reference: "op://Anastro – acme/Stripe/credential",
      connection: "c1",
      approval: "first-use",
      created_item: false,
      updated_at: "2026-01-02T00:00:00Z",
    },
  ],
  needed: [{ name: "DATABASE_URL", last_seen: "2026-01-03T00:00:00Z" }],
  settings: { allow_save: true, save_approval: "always" },
};

const save: SecretSave = {
  id: "s1",
  name: "WEBHOOK_SECRET",
  kind: "password",
  connection: "c1",
  vault: "Anastro – acme",
  title: "ios-app · WEBHOOK_SECRET",
  replace: false,
  bind: true,
  status: "pending_approval",
  acting_as: "u1",
  host: "api.stripe.com",
  command: "stripe listen --print-secret | anastro-secret save WEBHOOK_SECRET --bind",
  created_at: "2026-01-04T00:00:00Z",
};

/** ios-app (acme's) has the secrets; api-server, in your personal org, has none. */
const forIos = <T,>(body: T, otherwise: unknown) => (_: Call, p: Record<string, string>) => (p.project === ios.id ? body : otherwise);

const routes = {
  ...signedIn,
  "GET /v1/auth/whoami": { ...me, onepassword: true },
  "GET /v1/orgs/:org/secrets/connections": (_: Call, p: Record<string, string>) =>
    p.org === acme.id
      ? [connection(), connection({ id: "c2", label: "Mine", user: "u1", status: "broken", status_detail: "invalid token", write_vault: null })]
      : [],
  "GET /v1/projects/:project/secrets": forIos(secrets, { bindings: [], needed: [], settings: { allow_save: false, save_approval: "always" } }),
  "GET /v1/projects/:project/secret-approvals": [],
  "GET /v1/projects/:project/secret-saves": forIos([save], []),
};

test("lists the org's connections and links to each project's secrets", async () => {
  fakeApi(routes);
  renderApp("/settings/secrets");
  const org = await screen.findByTestId("connection-1Password");
  expect(org).toHaveTextContent("Org");
  expect(org).toHaveTextContent("Vaults: Anastro – acme · agents save to Anastro – acme");
  const mine = screen.getByTestId("connection-Mine");
  expect(mine).toHaveTextContent("Personal");
  expect(mine).toHaveTextContent("1Password refused its token: invalid token");
  expect(screen.getByRole("link", { name: `${ios.name} settings` })).toHaveAttribute("href", `/projects/${ios.id}/settings`);
});

test("a project's settings list its bindings, what its machines need and what agents saved", async () => {
  fakeApi(routes);
  renderApp(`/projects/${ios.id}/settings`);
  expect(await screen.findByTestId(`binding-${ios.name}-STRIPE_KEY`)).toHaveTextContent("First use per machine");
  expect(screen.getByText("DATABASE_URL")).toBeInTheDocument();
  const card = await screen.findByTestId("save-WEBHOOK_SECRET");
  expect(card).toHaveTextContent("for api.stripe.com");
  expect(card).toHaveTextContent("stripe listen --print-secret");
});

test("a project in an org without 1Password says where to connect it", async () => {
  fakeApi(routes);
  renderApp(`/projects/${api.id}/settings`);
  const section = await screen.findByRole("region", { name: "Secrets" });
  await waitFor(() => expect(section).toHaveTextContent("Connect 1Password for frank in Settings → Secrets to bind some."));
});

test("approves a save under another name and in another vault", async () => {
  const fake = fakeApi({
    ...routes,
    "GET /v1/orgs/:org/secrets/connections": (_: Call, p: Record<string, string>) =>
      p.org === acme.id ? [connection({ vaults: connection().vaults.map((v) => ({ ...v, enabled: true })) })] : [],
    "POST /v1/projects/:project/secret-saves/:save": { ...save, status: "queued" },
  });
  renderApp(`/projects/${ios.id}/settings`);
  const card = await screen.findByTestId("save-WEBHOOK_SECRET");
  fireEvent.click(within(card).getByRole("button", { name: "Change" }));
  fireEvent.change(await screen.findByRole("textbox", { name: "Name" }), { target: { value: "STRIPE_WEBHOOK_SECRET" } });
  await choose("Vault", "Shared");
  const dialog = screen.getByRole("dialog");
  fireEvent.click(within(dialog).getByRole("button", { name: "Save to 1Password" }));
  await waitFor(() =>
    expect(fake.find("POST", `/v1/projects/${ios.id}/secret-saves/s1`)[0]?.body).toEqual({ approve: true, name: "STRIPE_WEBHOOK_SECRET", vault: "v2" }),
  );
});

test("connects a service account, then picks its vaults and write vault", async () => {
  const fake = fakeApi({
    ...routes,
    "GET /v1/orgs/:org/secrets/connections": [],
    "POST /v1/orgs/:org/secrets/connections": connection({ vaults: connection().vaults.map((v) => ({ ...v, enabled: true })), write_vault: null }),
    "PATCH /v1/orgs/:org/secrets/connections/:connection": connection(),
  });
  renderApp("/settings/secrets");
  fireEvent.click(await screen.findByRole("button", { name: "Connect 1Password" }));
  fireEvent.change(screen.getByLabelText("Service account token"), { target: { value: " ops_token " } });
  fireEvent.click(screen.getByRole("button", { name: "Connect" }));
  await waitFor(() => expect(fake.find("POST", `/v1/orgs/${acme.id}/secrets/connections`)[0]?.body).toEqual({ token: "ops_token", personal: false }));

  const shared = await screen.findByRole("checkbox", { name: "Shared" });
  fireEvent.click(shared);
  await choose("Write vault", "Anastro – acme");
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() =>
    expect(fake.find("PATCH", `/v1/orgs/${acme.id}/secrets/connections/c1`)[0]?.body).toEqual({ vaults: ["v1"], write_vault: "v1" }),
  );
});

test("binds a needed name to a field picked from the vault", async () => {
  const fake = fakeApi({
    ...routes,
    "GET /v1/orgs/:org/secrets/connections/:connection/vaults/:vault/items": [{ id: "i1", title: "Postgres", category: "DATABASE" }],
    "GET /v1/orgs/:org/secrets/connections/:connection/vaults/:vault/items/:item": {
      id: "i1",
      title: "Postgres",
      category: "DATABASE",
      fields: [{ id: "f1", label: "url", reference: "op://Anastro – acme/Postgres/url" }],
    },
    "PUT /v1/projects/:project/secrets/:name": secrets.bindings[0],
  });
  renderApp(`/projects/${ios.id}/settings`);
  const need = (await screen.findByText("DATABASE_URL")).closest("[data-slot=settings-row]") as HTMLElement;
  fireEvent.click(within(need).getByRole("button", { name: "Bind" }));
  fireEvent.click(await screen.findByRole("option", { name: /Postgres/ }));
  fireEvent.click(await screen.findByRole("button", { name: "url" }));
  expect(screen.getByLabelText("Reference")).toHaveValue("op://Anastro – acme/Postgres/url");
  await choose("Approval", "Every start");
  fireEvent.click(screen.getByRole("button", { name: "Bind" }));
  await waitFor(() =>
    expect(fake.find("PUT", `/v1/projects/${ios.id}/secrets/DATABASE_URL`)[0]?.body).toEqual({
      reference: "op://Anastro – acme/Postgres/url",
      approval: "every-use",
      connection: "c1",
    }),
  );
});

test("approves an agent's save and turns saving off", async () => {
  const fake = fakeApi({
    ...routes,
    "POST /v1/projects/:project/secret-saves/:save": { ...save, status: "queued" },
    "PUT /v1/projects/:project/secret-settings": { allow_save: false, save_approval: "always" },
  });
  renderApp(`/projects/${ios.id}/settings`);
  const card = await screen.findByTestId("save-WEBHOOK_SECRET");
  fireEvent.click(within(card).getByRole("button", { name: "Save to 1Password" }));
  await waitFor(() => expect(fake.find("POST", `/v1/projects/${ios.id}/secret-saves/s1`)[0]?.body).toEqual({ approve: true }));
  fireEvent.click(within(screen.getByRole("region", { name: "Secrets" })).getByRole("switch", { name: "Agents save secrets" }));
  await waitFor(() =>
    expect(fake.find("PUT", `/v1/projects/${ios.id}/secret-settings`)[0]?.body).toEqual({ allow_save: false, save_approval: "always" }),
  );
});

test("a connect 1Password refuses says why in the dialog", async () => {
  fakeApi({ ...routes, "POST /v1/orgs/:org/secrets/connections": () => problem(400, "1Password refused the token") });
  renderApp("/settings/secrets");
  fireEvent.click(await screen.findByRole("button", { name: "Connect 1Password" }));
  fireEvent.change(screen.getByLabelText("Service account token"), { target: { value: "ops_bad" } });
  fireEvent.click(screen.getByRole("button", { name: "Connect" }));
  expect(await screen.findByText("1Password refused the token")).toBeInTheDocument();
});

test("with 1Password off, settings don't show secrets", async () => {
  fakeApi({ ...routes, "GET /v1/auth/whoami": me });
  renderApp(`/projects/${ios.id}/settings`);
  await screen.findByRole("region", { name: "Members" });
  expect(screen.queryByRole("region", { name: "Secrets" })).not.toBeInTheDocument();
});

test("with 1Password off, Settings has no Secrets page and says how to turn it on", async () => {
  fakeApi({ ...routes, "GET /v1/auth/whoami": me });
  renderApp("/settings/secrets");
  expect(await screen.findByTestId("onepassword-disabled")).toHaveTextContent("This cluster has 1Password turned off");
  const nav = screen.getByRole("navigation", { name: "Settings sections" });
  expect(within(nav).getByRole("link", { name: "Connectors" })).toBeInTheDocument();
  expect(within(nav).queryByRole("link", { name: "Secrets" })).not.toBeInTheDocument();
  fireEvent.change(within(nav).getByLabelText("Search settings"), { target: { value: "1password" } });
  expect(within(nav).queryByText("1Password connections")).not.toBeInTheDocument();
});
