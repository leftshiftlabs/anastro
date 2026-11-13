import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import { useSettings } from "@/lib/settings";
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
  const terminal = document.createElement("div");
  terminal.dataset.terminalId = "term-1";
  const input = document.createElement("textarea");
  terminal.append(input);
  document.body.append(terminal);
  press(input);
  expect(screen.queryByRole("dialog", { name: "Command palette" })).not.toBeInTheDocument();
  terminal.remove();
  press();
  const dialog = await palette();
  expect(within(dialog).getByText("Actions")).toBeInTheDocument();
  expect(within(dialog).getByRole("option", { name: /New thread in api-server/ })).toBeInTheDocument();
  // Newest first.
  const recent = await within(dialog).findAllByRole("option", { name: /Release notes|Fix flaky/ });
  expect(recent.map((o) => o.textContent)).toEqual([expect.stringContaining("Release notes"), expect.stringContaining("Fix flaky auth test")]);

  const query = within(dialog).getByRole("combobox");
  fireEvent.change(query, { target: { value: "flaky" } });
  expect(within(dialog).getByText("Threads")).toBeInTheDocument();
  expect(within(dialog).queryByText("Release notes")).not.toBeInTheDocument();
  fireEvent.keyDown(query, { key: "Enter" });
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

test("the palette goes to a file, searches contents, copies the thread's reference, opens usage and sets the appearance", async () => {
  const writeText = vi.fn(async () => {});
  Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
  setup();
  const { router } = renderApp("/projects/p1/threads/t1");
  await screen.findByRole("textbox", { name: "Message" });
  press();
  let dialog = await palette();
  fireEvent.click(await within(dialog).findByRole("option", { name: /Copy thread reference/ }));
  expect(writeText).toHaveBeenCalledWith(`[Fix flaky auth test](${window.location.origin}/projects/p1/threads/t1)`);

  press();
  dialog = await palette();
  fireEvent.click(within(dialog).getByRole("option", { name: /Go to file/ }));
  expect(await screen.findByRole("dialog", { name: "File picker" })).toBeInTheDocument();
  fireEvent.keyDown(document.activeElement!, { key: "Escape" });
  await waitFor(() => expect(screen.queryByRole("dialog", { name: "File picker" })).not.toBeInTheDocument());

  press();
  dialog = await palette();
  fireEvent.click(within(dialog).getByRole("option", { name: /Search project contents/ }));
  expect(await screen.findByRole("dialog", { name: "Search in files" })).toBeInTheDocument();
  fireEvent.keyDown(document.activeElement!, { key: "Escape" });
  await waitFor(() => expect(screen.queryByRole("dialog", { name: "Search in files" })).not.toBeInTheDocument());

  press();
  dialog = await palette();
  fireEvent.click(within(dialog).getByRole("option", { name: /Change appearance/ }));
  fireEvent.click(await within(dialog).findByRole("option", { name: /System/ }));
  expect(useSettings.getState().appearance).toBe("system");

  // mod+U opens usage too.
  fireEvent.keyDown(document.body, { key: "u", code: "KeyU", ctrlKey: true });
  await waitFor(() => expect(router.state.location.pathname).toBe("/settings/usage"));
});

test("F6 and Shift+F6 move the focus between the sidebar, the chat and the panel", async () => {
  useUi.setState({ panel: { open: true, width: 540 }, threads: { t1: { tabs: [{ id: "machine", kind: "machine" }], tab: "machine", width: 540 } } });
  vi.stubGlobal("innerWidth", 1600);
  setup();
  renderApp("/projects/p1/threads/t1");
  const message = await screen.findByRole("textbox", { name: "Message" });
  const sidebar = screen.getByRole("complementary", { name: "Navigation" });
  const inspector = await screen.findByRole("complementary", { name: "Inspector" });
  sidebar.querySelector<HTMLElement>("button")!.focus();
  fireEvent.keyDown(document.activeElement!, { key: "F6", code: "F6" });
  expect(document.activeElement).toBe(message);
  fireEvent.keyDown(document.activeElement!, { key: "F6", code: "F6" });
  expect(inspector.contains(document.activeElement)).toBe(true);
  fireEvent.keyDown(document.activeElement!, { key: "F6", code: "F6", shiftKey: true });
  expect(document.activeElement).toBe(message);
  fireEvent.keyDown(document.activeElement!, { key: "F6", code: "F6", shiftKey: true });
  expect(sidebar.contains(document.activeElement)).toBe(true);
});
