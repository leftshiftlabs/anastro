import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, test } from "vitest";
import { useKeybindings } from "@/lib/keybindings";
import { searchSettings } from "@/lib/settings-search";
import { useSettings } from "@/lib/settings";
import { useUi } from "@/lib/store";
import { choose, fakeApi, renderApp, signedIn } from "@/test/fake-api";

test("settings search finds a setting by its words and opens its page", async () => {
  expect(searchSettings("contrast")[0]?.to).toBe("/settings/appearance");
  expect(searchSettings("supervised")[0]?.id).toBe("default-access");
  for (const query of ["Claude", "Claude subscription", "setup-token"]) {
    expect(searchSettings(query)[0]?.to).toBe("/settings/inference");
  }
  expect(searchSettings("nothing like this")).toEqual([]);
  fakeApi(signedIn);
  const { router } = renderApp("/settings");
  const search = await screen.findByRole("combobox", { name: "Search settings" });
  await userEvent.setup().type(search, "hide test");
  const results = screen.getByRole("listbox", { name: "Settings search results" });
  expect(within(results).getByRole("option", { name: /Hide test files/ })).toBeInTheDocument();
  fireEvent.keyDown(search, { key: "Enter" });
  await waitFor(() => expect(router.state.location.pathname).toBe("/settings/diff"));
  expect(await screen.findByRole("switch", { name: "Hide test files" })).toBeInTheDocument();
});

test("Appearance: the color scheme and contrast reach the page", async () => {
  fakeApi(signedIn);
  renderApp("/settings/appearance");
  fireEvent.click(await screen.findByRole("button", { name: "Dark" }));
  await waitFor(() => expect(document.documentElement).toHaveClass("dark"));
  expect(useSettings.getState().appearance).toBe("dark");
  fireEvent.change(screen.getByRole("slider", { name: "Contrast" }), { target: { value: "150" } });
  await waitFor(() => expect(document.documentElement.style.getPropertyValue("--appearance-contrast-boost")).toBe("50%"));
  fireEvent.click(screen.getByRole("button", { name: "Reset contrast to default" }));
  expect(useSettings.getState().contrast).toBe(100);
  const code = screen.getByRole("textbox", { name: "Code font" });
  fireEvent.change(code, { target: { value: "JetBrains Mono" } });
  fireEvent.blur(code);
  await waitFor(() => expect(document.documentElement.style.getPropertyValue("--font-mono")).toMatch(/^"JetBrains Mono", /));
  await choose("Effort display", "Bars");
  expect(useSettings.getState().effortDisplay).toBe("bars");
});

test("Keybindings: a new shortcut is recorded, a key another command has is flagged, and Reset puts the default back", async () => {
  fakeApi(signedIn);
  renderApp("/settings/keybindings");
  fireEvent.click(await screen.findByRole("button", { name: /^Edit shortcut for Pin or Unpin Thread/ }));
  const field = screen.getByRole("textbox", { name: "Keybinding for Pin or Unpin Thread" });
  fireEvent.keyDown(field, { code: "KeyK", key: "k", ctrlKey: true, metaKey: true });
  expect(await screen.findByLabelText("Conflicts with Command Palette")).toBeInTheDocument();
  fireEvent.keyDown(field, { code: "KeyP", key: "p", ctrlKey: true, metaKey: true, altKey: true });
  fireEvent.keyDown(field, { key: "Enter" });
  expect(useKeybindings.getState().custom["thread.pin"]).toEqual(["mod+alt+p"]);
  expect(await screen.findByRole("button", { name: /^Edit shortcut for Pin or Unpin Thread: Ctrl\+Alt\+P/ })).toBeInTheDocument();

  await userEvent.setup().type(screen.getByRole("textbox", { name: "Search keybindings" }), "palette");
  expect(screen.queryByText("Pin or Unpin Thread")).not.toBeInTheDocument();
  expect(screen.getByText("Command Palette")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Reset all" }));
  expect(useKeybindings.getState().custom).toEqual({});
});

test("Diff and Defaults keep their choices in this browser", async () => {
  fakeApi({ ...signedIn, "GET /v1/inference/models": { object: "list", data: [] } });
  renderApp("/settings/diff");
  fireEvent.click(await screen.findByRole("switch", { name: "Open the diff when a turn changes files" }));
  expect(useSettings.getState().proactiveDiff).toBe(true);
  fireEvent.click(screen.getByRole("switch", { name: "Hide whitespace changes" }));
  expect(useUi.getState().diffPrefs.ignoreWhitespace).toBe(true);
  await choose("Default diff layout", "Split");
  expect(useUi.getState().diffPrefs.layout).toBe("split");
});

test("Usage: the period's tokens, by day and by model", async () => {
  useUi.setState({ org: "o2" });
  const today = new Date().toISOString().slice(0, 10);
  const api = fakeApi({
    ...signedIn,
    "GET /v1/inference/accounts": [],
    "GET /v1/inference/usage": [
      { day: today, account: "a1", model: "gpt-5", requests: 4, input_tokens: 1_000, output_tokens: 500, cached_tokens: 200 },
      { day: today, account: "a1", model: "claude-opus", requests: 1, input_tokens: 400, output_tokens: 100, cached_tokens: 0 },
    ],
  });
  renderApp("/settings/usage");
  expect(await screen.findByLabelText("2,000 tokens")).toBeInTheDocument();
  expect(screen.getByText("5 requests · 200 cached input")).toBeInTheDocument();
  expect(screen.getByRole("cell", { name: "gpt-5" })).toBeInTheDocument();
  await choose("Usage period", "7 days");
  await waitFor(() => {
    const since = api.calls.filter((c) => c.path === "/v1/inference/usage").at(-1)?.query.get("since") ?? "";
    expect(Date.now() - Date.parse(since)).toBeLessThan(8 * 86_400_000);
  });
});

test("About shows the cluster's release and this app's build commit", async () => {
  fakeApi({ ...signedIn, "GET /v1/version": { version: "0.1.0", git_sha: "efb90e2c9844400664cbe2879d48659b76a2e8c4", image_version: "27", client_protocol: 1 } });
  renderApp("/settings/about");
  expect(await screen.findByRole("button", { name: "Copy version 0.1.0 · release 27 · efb90e2c9844" })).toBeInTheDocument();
  expect(screen.getByRole("button", { name: /^Copy build / })).toBeInTheDocument();
  expect(searchSettings("commit hash")[0]?.id).toBe("app-build");
});
