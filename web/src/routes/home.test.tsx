import { fireEvent, screen, waitFor } from "@testing-library/react";
import { expect, test } from "vitest";
import { useDrafts } from "@/lib/drafts";
import { useUi } from "@/lib/store";
import { fakeApi, renderApp, signedIn } from "@/test/fake-api";

const docs = { id: "p3", org_id: "o1", name: "docs", created_at: "2026-01-01T00:00:00Z" };

test("with no thread open, it asks you to pick one; with no project, to add one", async () => {
  fakeApi(signedIn);
  const view = renderApp("/");
  expect(await screen.findByText("Pick a thread to continue")).toBeInTheDocument();
  expect(screen.getByText("No active thread")).toBeInTheDocument();
  view.unmount();

  fakeApi({ ...signedIn, "GET /v1/projects": [] });
  renderApp("/");
  expect(await screen.findByText("Add a project to start")).toBeInTheDocument();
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
