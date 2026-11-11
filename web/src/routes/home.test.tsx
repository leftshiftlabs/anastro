import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { expect, test } from "vitest";
import { useDrafts } from "@/lib/drafts";
import { useUi } from "@/lib/store";
import { choose, fakeApi, renderApp, signedIn, thread } from "@/test/fake-api";

const docs = { id: "p3", org_id: "o1", name: "docs", created_at: "2026-01-01T00:00:00Z" };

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
  fireEvent.change(within(dialog).getByRole("textbox", { name: "Project name" }), { target: { value: "docs" } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Add project" }));
  await waitFor(() => expect(router.state.location.pathname).toBe("/projects/p3"));
  expect(api.find("POST", "/v1/projects")[0].body).toEqual({ org: "o1", name: "docs" });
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
