import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import { useUi } from "@/lib/store";
import { FakeEventSource, fakeApi, renderApp, signedIn, thread } from "@/test/fake-api";

beforeEach(() => {
  FakeEventSource.instances = [];
  vi.stubGlobal("EventSource", FakeEventSource);
});

const threads = [
  thread({ id: "t1", title: "Fix flaky auth test", created_at: "2026-01-02T00:00:00Z" }).thread,
  thread({ id: "t2", title: "Release notes", created_at: "2026-01-03T00:00:00Z" }).thread,
];

function setup() {
  return fakeApi({
    ...signedIn,
    "GET /v1/threads": (c: { query: URLSearchParams }) => (c.query.get("project") === "p1" ? threads : []),
    "GET /v1/threads/:id": thread(),
    "GET /v1/threads/:id/entries": { entries: [], next_before: null },
  });
}

const palette = () => screen.findByRole("dialog", { name: "Command palette" });
const press = (target: Element = document.body) => fireEvent.keyDown(target, { key: "k", code: "KeyK", ctrlKey: true });

test("⌘K opens the palette: actions, recent threads, and a search across projects and threads", async () => {
  setup();
  const { router } = renderApp("/projects/p1");
  await screen.findByRole("textbox", { name: "Message" });
  press();
  const dialog = await palette();
  expect(within(dialog).getByText("Actions")).toBeInTheDocument();
  expect(within(dialog).getByRole("option", { name: /New thread in api-server/ })).toBeInTheDocument();
  // Newest first.
  const recent = await within(dialog).findAllByRole("option", { name: /Release notes|Fix flaky/ });
  expect(recent.map((o) => o.textContent)).toEqual([expect.stringContaining("Release notes"), expect.stringContaining("Fix flaky auth test")]);

  const input = within(dialog).getByRole("combobox");
  fireEvent.change(input, { target: { value: "flaky" } });
  expect(within(dialog).getByText("Threads")).toBeInTheDocument();
  expect(within(dialog).queryByText("Release notes")).not.toBeInTheDocument();
  fireEvent.keyDown(input, { key: "Enter" });
  await waitFor(() => expect(router.state.location.pathname).toBe("/projects/p1/threads/t1"));
  expect(screen.queryByRole("dialog", { name: "Command palette" })).not.toBeInTheDocument();

  // ⌘K again closes it.
  press();
  await palette();
  press();
  await waitFor(() => expect(screen.queryByRole("dialog", { name: "Command palette" })).not.toBeInTheDocument());
});

test("the palette's submenus and actions: appearance, the panel, find in the thread", async () => {
  setup();
  renderApp("/projects/p1/threads/t1");
  await screen.findByRole("textbox", { name: "Message" });
  press();
  let dialog = await palette();
  fireEvent.click(within(dialog).getByRole("option", { name: /Change appearance/ }));
  fireEvent.click(await within(dialog).findByRole("option", { name: /Light/ }));
  expect(useUi.getState().theme).toBe("light");
  useUi.getState().setTheme("dark");

  press();
  dialog = await palette();
  const panel = useUi.getState().panel.open;
  fireEvent.click(within(dialog).getByRole("option", { name: /Toggle right panel/ }));
  expect(useUi.getState().panel.open).toBe(!panel);

  press();
  dialog = await palette();
  fireEvent.click(within(dialog).getByRole("option", { name: /Find in current thread/ }));
  expect(await screen.findByRole("searchbox", { name: "Find in thread" })).toBeInTheDocument();
});

test("Backspace on an empty query leaves a submenu", async () => {
  setup();
  renderApp("/projects/p1");
  await screen.findByRole("textbox", { name: "Message" });
  press();
  const dialog = await palette();
  fireEvent.click(within(dialog).getByRole("option", { name: /New thread in\.\.\./ }));
  expect(await within(dialog).findByRole("option", { name: "api-server" })).toBeInTheDocument();
  fireEvent.keyDown(within(dialog).getByRole("combobox"), { key: "Backspace" });
  expect(await within(dialog).findByText("Actions")).toBeInTheDocument();
});
