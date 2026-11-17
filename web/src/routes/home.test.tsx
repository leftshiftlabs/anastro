import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { expect, test, vi } from "vitest";
import { useDrafts } from "@/lib/drafts";
import { activateAccountStorage } from "@/lib/account-storage";
import { useUi } from "@/lib/store";
import { choose, fakeApi, me, problem, renderApp, signedIn, thread } from "@/test/fake-api";

const docs = { id: "p3", org_id: "o1", name: "docs", display_name: "docs", created_at: "2026-01-01T00:00:00Z" };
const oneOff = { id: "scratch", org_id: "o1", name: "One-off threads", display_name: "One-off threads", one_off_for: "u1", created_at: "2026-01-01T00:00:00Z" };

test("a cold launch waits for the organization before deciding there are no projects", async () => {
  let finish!: () => void;
  const orgsReady = new Promise<void>((resolve) => { finish = resolve; });
  fakeApi(signedIn);
  const fetch = globalThis.fetch;
  vi.stubGlobal("fetch", async (request: Request) => {
    if (new URL(request.url).pathname === "/v1/orgs") await orgsReady;
    return fetch(request);
  });
  const { router, queryClient } = renderApp("/");
  await waitFor(() => expect(queryClient.getQueryState(["projects"])?.status).toBe("success"));
  expect(router.state.location.pathname).toBe("/");
  finish();
  expect(await screen.findByText("Pick a thread to continue")).toBeInTheDocument();
  expect(router.state.location.pathname).toBe("/");
});

test("starts a one-off thread with no named projects and keeps its history in the sidebar", async () => {
  let resolved = false;
  const detail = thread({ id: "t9", project: oneOff.id, title: "Explain this" });
  const api = fakeApi({
    ...signedIn,
    "GET /v1/projects": () => resolved ? [oneOff] : [],
    "POST /v1/orgs/:org/one-off-project": () => { resolved = true; return oneOff; },
    "GET /v1/threads": () => resolved ? [detail.thread] : [],
    "POST /v1/threads": detail,
    "GET /v1/threads/:id": detail,
    "GET /v1/threads/:id/entries": { entries: [], next_before: null },
  });
  const { router } = renderApp("/welcome");
  fireEvent.click(await screen.findByRole("link", { name: "Start one-off thread" }));
  const box = await screen.findByRole("textbox", { name: "Message" });
  expect(screen.getByRole("heading", { name: "New one-off thread" })).toBeInTheDocument();
  fireEvent.change(box, { target: { value: "Explain this" } });
  fireEvent.keyDown(box, { key: "Enter" });
  await waitFor(() => expect(router.state.location.pathname).toBe("/projects/scratch/threads/t9"));
  expect(api.find("POST", "/v1/threads")[0].body).toMatchObject({ project: "scratch", message: "Explain this" });
  expect(api.find("POST", "/v1/projects")).toHaveLength(0);
  const nav = screen.getByRole("complementary", { name: "Navigation" });
  expect(await within(nav).findByRole("link", { name: /Explain this/ })).toBeInTheDocument();
  expect(within(nav).queryByRole("button", { name: "One-off threads actions" })).not.toBeInTheDocument();
});

test("moves a project draft and attachments to a one-off thread and back", async () => {
  fakeApi({ ...signedIn, "POST /v1/orgs/:org/one-off-project": oneOff });
  const { router } = renderApp("/projects/p1");
  const box = await screen.findByRole("textbox", { name: "Message" });
  fireEvent.change(box, { target: { value: "Write a note" } });
  useDrafts.getState().setFiles("new:p1", [{ name: "notes.md", media_type: "text/markdown", data: "aGk=" }]);
  await choose("Project: api-server", "No project (one-off)");
  await waitFor(() => expect(router.state.location.pathname).toBe("/one-off"));
  expect(await screen.findByRole("textbox", { name: "Message" })).toHaveValue("Write a note");
  expect(useDrafts.getState().files["new:one-off:o1:u1"]).toHaveLength(1);
  await choose("Project: No project", "api-server");
  await waitFor(() => expect(router.state.location.pathname).toBe("/projects/p1"));
  expect(await screen.findByRole("textbox", { name: "Message" })).toHaveValue("Write a note");
  expect(useDrafts.getState().files["new:p1"]).toHaveLength(1);
});

test("a prompt link without a project opens a one-off draft", async () => {
  fakeApi({ ...signedIn, "GET /v1/projects": [], "POST /v1/orgs/:org/one-off-project": oneOff });
  const { router } = renderApp("/new?prompt=Explain%20this");
  expect(await screen.findByRole("textbox", { name: "Message" })).toHaveValue("Explain this");
  expect(router.state.location.pathname).toBe("/one-off");
});

test("a failed one-off scope can be retried", async () => {
  let fail = true;
  fakeApi({ ...signedIn, "POST /v1/orgs/:org/one-off-project": () => fail ? problem(503, "Temporarily unavailable") : oneOff });
  renderApp("/one-off");
  expect(await screen.findByText("Temporarily unavailable")).toBeInTheDocument();
  fail = false;
  fireEvent.click(screen.getByRole("button", { name: "Try again" }));
  expect(await screen.findByRole("textbox", { name: "Message" })).toBeInTheDocument();
});

test("one-off drafts and scopes follow the selected org", async () => {
  const api = fakeApi({
    ...signedIn,
    "POST /v1/orgs/:org/one-off-project": (_call: unknown, { org }: Record<string, string>) => ({ ...oneOff, id: `scratch-${org}`, org_id: org }),
  });
  const { router } = renderApp("/one-off");
  fireEvent.change(await screen.findByRole("textbox", { name: "Message" }), { target: { value: "Personal draft" } });
  const nav = screen.getByRole("complementary", { name: "Navigation" });
  fireEvent.click(within(nav).getByRole("button", { name: "Org: frank" }));
  fireEvent.click(await screen.findByRole("menuitemradio", { name: "acme" }));
  await waitFor(() => expect(useUi.getState().org).toBe("o2"));
  await router.navigate({ to: "/one-off" });
  expect(await screen.findByRole("textbox", { name: "Message" })).toHaveValue("");
  expect(useUi.getState().drafts["new:one-off:o1:u1"]).toBe("Personal draft");
  expect(api.find("POST", "/v1/orgs/o2/one-off-project")).toHaveLength(1);
});

test("archived one-off threads remain available in settings", async () => {
  const archived = thread({ id: "old", project: oneOff.id, title: "Old one-off", archived_at: "2026-01-01T00:00:00Z" }).thread;
  fakeApi({ ...signedIn, "GET /v1/projects": [oneOff], "GET /v1/threads": [archived] });
  renderApp("/settings/archived");
  expect(await within(await screen.findByRole("main")).findByText("Old one-off")).toBeInTheDocument();
});

test("with no thread open, it asks you to pick one; with no project, to add one", async () => {
  fakeApi(signedIn);
  const view = renderApp("/");
  expect(await screen.findByText("Pick a thread to continue")).toBeInTheDocument();
  expect(screen.getByText("No active thread")).toBeInTheDocument();
  view.unmount();

  // The first time, with no project, the Welcome page; after it, the hero's Add project.
  const api = fakeApi({
    ...signedIn,
    "GET /v1/projects": [],
    "GET /v1/inference/accounts": [],
    "GET /v1/orgs/:org/mcp-servers": [],
    "POST /v1/projects": docs,
  });
  const { router } = renderApp("/");
  expect(await screen.findByRole("heading", { name: "Welcome to Anastro" })).toBeInTheDocument();
  expect(router.state.location.pathname).toBe("/welcome");
  expect(await within(screen.getByRole("region", { name: "Models" })).findByRole("link", { name: "Link an account" })).toHaveAttribute("href", "/settings/inference");
  fireEvent.click(screen.getByRole("button", { name: "Skip for now" }));
  expect(await screen.findByText("What should we work on?")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Add project" }));
  const dialog = await screen.findByRole("dialog", { name: "Add project" });
  fireEvent.change(within(dialog).getByRole("textbox", { name: "Project name" }), { target: { value: "My Docs" } });
  expect(within(dialog).getByText("my-docs", { selector: "span" })).toBeInTheDocument();
  fireEvent.click(within(dialog).getByRole("button", { name: "Add project" }));
  await waitFor(() => expect(router.state.location.pathname).toBe("/projects/p3"));
  expect(api.find("POST", "/v1/projects")[0].body).toEqual({ org: "o1", name: "my-docs", display_name: "My Docs" });
});

test("a new thread shows the cluster's default access, and asks for the mode you pick", async () => {
  const api = fakeApi({
    ...signedIn,
    "GET /v1/threads/defaults": { access: "full" },
    "POST /v1/threads": thread({ id: "t9" }),
    "GET /v1/threads/:id": thread({ id: "t9" }),
    "GET /v1/threads/:id/entries": { entries: [], next_before: null },
  });
  renderApp("/projects/p1");
  await waitFor(() => expect(screen.getByRole("combobox", { name: "Access mode" })).toHaveTextContent("Full access"));
  await choose("Access mode", /^Supervised/);
  expect(screen.getByRole("combobox", { name: "Access mode" })).toHaveTextContent("Supervised");
  const box = screen.getByRole("textbox", { name: "Message" });
  fireEvent.change(box, { target: { value: "look but don't touch" } });
  fireEvent.keyDown(box, { key: "Enter" });
  await waitFor(() => expect(api.find("POST", "/v1/threads")).toHaveLength(1));
  expect(api.find("POST", "/v1/threads")[0].body).toMatchObject({ message: "look but don't touch", access: "supervised" });
});

test("the new thread's headline picks its project, and the draft goes along", async () => {
  fakeApi({ ...signedIn, "GET /v1/projects": [...signedIn["GET /v1/projects"], docs] });
  const { router } = renderApp("/projects/p1");
  expect(await screen.findByRole("heading", { name: "What should we build in api-server?" })).toBeInTheDocument();
  const box = screen.getByRole("textbox", { name: "Message" });
  fireEvent.change(box, { target: { value: "write the release notes" } });
  useDrafts.getState().setFiles("new:p1", [{ name: "notes.md", media_type: "text/markdown", data: "aGk=" }]);

  fireEvent.click(screen.getByRole("combobox", { name: "Project: api-server" }));
  fireEvent.change(await screen.findByRole("combobox", { name: "Search projects" }), { target: { value: "do" } });
  expect(screen.queryByRole("option", { name: "api-server" })).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole("option", { name: "docs" }));
  await waitFor(() => expect(router.state.location.pathname).toBe("/projects/p3"));
  expect(await screen.findByRole("heading", { name: "What should we build in docs?" })).toBeInTheDocument();
  expect(useUi.getState().drafts).toEqual({ "new:p3": "write the release notes" });
  expect(useDrafts.getState().files).toEqual({ "new:p3": [{ name: "notes.md", media_type: "text/markdown", data: "aGk=" }] });
});

test("⌘Enter on a new thread's draft starts it in the background, the draft ready for the next", async () => {
  const api = fakeApi({ ...signedIn, "POST /v1/threads": thread({ id: "t9", title: "First" }) });
  const { router } = renderApp("/projects/p1");
  const box = await screen.findByRole("textbox", { name: "Message" });
  fireEvent.change(box, { target: { value: "first" } });
  fireEvent.keyDown(box, { key: "Enter", metaKey: true });
  await waitFor(() => expect(api.find("POST", "/v1/threads")).toHaveLength(1));
  expect(await screen.findByText(/Started “First” in the background/)).toBeInTheDocument();
  expect(router.state.location.pathname).toBe("/projects/p1");
  expect(box).toHaveValue("");
});

test("a prompt link opens a new thread in its project with the prompt in the composer", async () => {
  fakeApi({ ...signedIn, "GET /v1/projects": [...signedIn["GET /v1/projects"], docs] });
  activateAccountStorage(window.location.origin, me.id, me.device);
  useUi.getState().setDraft("new:p3", "my notes");
  const { router } = renderApp("/new?prompt=Fix%20the%20docs%0A-%20all%20of%20them&project=p3");
  await waitFor(() => expect(router.state.location.pathname).toBe("/projects/p3"));
  expect(await screen.findByRole("textbox", { name: "Message" })).toHaveValue("my notes\n\nFix the docs\n- all of them");
});

test("a prompt link that can't be opened says why", async () => {
  fakeApi(signedIn);
  renderApp(`/new?prompt=${encodeURIComponent(String.fromCharCode(0x200b))}`);
  expect(await screen.findByText("Could not open the link")).toBeInTheDocument();
  expect(screen.getByText(/only hidden characters/)).toBeInTheDocument();
});
