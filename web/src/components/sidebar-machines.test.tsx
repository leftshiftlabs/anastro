import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { expect, test } from "vitest";
import { fakeApi, machine, renderApp, signedIn, thread } from "@/test/fake-api";
import { useUi } from "@/lib/store";

const own = machine({ id: "m1", name: "go-dev", thread: "t1" });
const loose = machine({ id: "m9", name: "loose", thread: null, created_by: { kind: "user", id: "u1" } });

function setup() {
  fakeApi({
    ...signedIn,
    "GET /v1/machines": (c: { query: URLSearchParams }) => (c.query.get("thread") ? [own] : [own, loose]),
    "GET /v1/machines/:id": (_: unknown, p: Record<string, string>) => (p.id === "m9" ? loose : own),
    "GET /v1/threads/:id": thread({ status: "idle" }),
    "GET /v1/threads/:id/entries": { entries: [], next_before: null },
  });
}

const panelShows = async (name: string) => {
  const panel = await screen.findByRole("complementary", { name: "Inspector" });
  await waitFor(() => expect(within(panel).getByRole("heading", { name })).toBeInTheDocument());
};

test("on a project's page, a machine in the sidebar shows in the panel", async () => {
  setup();
  renderApp("/projects/p1");
  const nav = await screen.findByRole("complementary", { name: "Navigation" });
  fireEvent.click(await within(nav).findByRole("button", { name: /loose/ }));
  await panelShows("loose");
});

test("on pages outside a project, the sidebar stays on the project you were last in", async () => {
  setup();
  const { router } = renderApp("/projects/p1");
  const nav = await screen.findByRole("complementary", { name: "Navigation" });
  expect(await within(nav).findByRole("button", { name: /loose/ })).toBeInTheDocument();
  for (const to of ["/machines", "/fleet", "/settings"]) {
    await router.navigate({ to });
    expect(within(nav).getByRole("searchbox", { name: "Search threads" })).toBeInTheDocument();
    expect(await within(nav).findByRole("button", { name: /loose/ })).toBeInTheDocument();
  }
});

test("on the home page, a machine in the sidebar shows in the panel", async () => {
  setup();
  renderApp("/");
  const nav = await screen.findByRole("complementary", { name: "Navigation" });
  fireEvent.click(await within(nav).findByRole("button", { name: /loose/ }));
  await panelShows("loose");
});

test("with the panel closed, the page header opens it again", async () => {
  setup();
  for (const path of ["/", "/projects/p1", "/machines"]) {
    useUi.setState({ panel: { ...useUi.getState().panel, open: false } });
    const { unmount } = renderApp(path);
    fireEvent.click(await screen.findByRole("button", { name: "Toggle right panel" }));
    await screen.findByRole("complementary", { name: "Inspector" });
    unmount();
  }
});
