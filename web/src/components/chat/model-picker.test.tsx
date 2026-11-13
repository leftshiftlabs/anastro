import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { expect, test, vi } from "vitest";
import { MOD } from "@/lib/shortcuts";
import { useUi } from "@/lib/store";
import { fakeApi } from "@/test/fake-api";
import { TooltipProvider } from "../ui/tooltip";
import { ModelPicker, visibleModels } from "./model-picker";

const models = [
  { object: "model", account: "a1", account_kind: "codex-oauth", owned_by: "personal", id: "gpt-5" },
  { object: "model", account: "a1", account_kind: "codex-oauth", owned_by: "personal", id: "gpt-5-mini" },
  { object: "model", account: "a2", account_kind: "anthropic-api-key", owned_by: "work", id: "claude-opus" },
];

function renderPicker(model: string | null) {
  fakeApi({ "GET /v1/inference/models": { object: "list", data: models } });
  const onModel = vi.fn();
  render(
    <QueryClientProvider client={new QueryClient()}>
      <TooltipProvider delay={0}>
        <ModelPicker model={model} onModel={onModel} />
      </TooltipProvider>
    </QueryClientProvider>,
  );
  return onModel;
}

const open = () => fireEvent.keyDown(window, { key: "M", code: "KeyM", ctrlKey: true, shiftKey: true });
const jump = (n: number) => fireEvent.keyDown(window, { key: String(n), code: `Digit${n}`, ctrlKey: true });

test("on a phone the model chooser keeps the keyboard closed while browsing providers", async () => {
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {}, removeEventListener() {} }));
  const onModel = renderPicker("gpt-5");
  fireEvent.click(screen.getByRole("button", { name: "Model" }));
  const dialog = await screen.findByRole("dialog", { name: "Choose model" });
  const search = within(dialog).getByRole("combobox", { name: "Search models" });
  expect(search).not.toHaveFocus();
  const providers = await within(dialog).findByRole("toolbar", { name: "Providers" });
  expect(providers).toHaveAttribute("aria-orientation", "horizontal");
  fireEvent.click(await within(providers).findByRole("button", { name: "work (Anthropic API key)" }));
  expect(search).not.toHaveFocus();
  const option = await within(dialog).findByRole("option", { name: /claude-opus/ });
  fireEvent.click(within(option).getByRole("button", { name: "Add to favorites" }));
  expect(onModel).not.toHaveBeenCalled();
  fireEvent.click(option);
  expect(onModel).toHaveBeenCalledExactlyOnceWith("claude-opus");
  await waitFor(() => expect(screen.queryByRole("dialog", { name: "Choose model" })).not.toBeInTheDocument());
});

test("lists an account's favorites first, every account's in a search, and favorites alone", () => {
  const favorites = new Set(["a1/gpt-5-mini"]);
  const ids = (shown: string, q = "") => visibleModels(models, shown, q, favorites).map((m) => m.id);
  expect(ids("a1")).toEqual(["gpt-5-mini", "gpt-5"]);
  expect(ids("favorites")).toEqual(["gpt-5-mini"]);
  expect(ids("a2", "gpt")).toEqual(["gpt-5", "gpt-5-mini"]);
  expect(ids("a1", "work")).toEqual(["claude-opus"]);
});

test("⌘⇧M opens the picker on the model's account; the side switches accounts; ⌘1–9 picks", async () => {
  const onModel = renderPicker("claude-opus");
  open();
  const sidebar = await screen.findByRole("toolbar", { name: "Providers" });
  expect(within(sidebar).getByRole("button", { name: "work (Anthropic API key)" })).toHaveAttribute("aria-pressed", "true");
  expect(await screen.findByRole("option", { name: /claude-opus/ })).toBeInTheDocument();
  expect(screen.queryByRole("option", { name: /gpt-5/ })).not.toBeInTheDocument();

  fireEvent.click(within(sidebar).getByRole("button", { name: "personal (ChatGPT (Codex))" }));
  const options = screen.getAllByRole("option");
  expect(options.map((o) => within(o).getByText(/^gpt/).textContent)).toEqual(["gpt-5", "gpt-5-mini"]);
  expect(within(options[1]).getByText(`${MOD}2`)).toBeInTheDocument();
  jump(2);
  expect(onModel).toHaveBeenCalledWith("gpt-5-mini");
  await waitFor(() => expect(screen.queryByRole("toolbar", { name: "Providers" })).not.toBeInTheDocument());
});

test("a starred model is a favorite, shown first the next time", async () => {
  const onModel = renderPicker(null);
  open();
  const option = await screen.findByRole("option", { name: /gpt-5-mini/ });
  fireEvent.click(within(option).getByRole("button", { name: "Add to favorites" }));
  expect(useUi.getState().favoriteModels).toEqual(["a1/gpt-5-mini"]);
  fireEvent.keyDown(screen.getByRole("combobox", { name: "Search models" }), { key: "Escape" });
  await waitFor(() => expect(screen.queryByRole("toolbar", { name: "Providers" })).not.toBeInTheDocument());

  open();
  const sidebar = await screen.findByRole("toolbar", { name: "Providers" });
  expect(within(sidebar).getByRole("button", { name: "Favorites" })).toHaveAttribute("aria-pressed", "true");
  expect(screen.getAllByRole("option")).toHaveLength(1);
  jump(1);
  expect(onModel).toHaveBeenCalledWith("gpt-5-mini");
});

test("a search looks across the accounts", async () => {
  renderPicker(null);
  open();
  const input = await screen.findByRole("combobox", { name: "Search models" });
  await screen.findAllByRole("option");
  fireEvent.change(input, { target: { value: "opus" } });
  expect(screen.getAllByRole("option").map((o) => o.textContent)).toEqual([expect.stringContaining("claude-opus")]);
  expect(screen.queryByRole("toolbar", { name: "Providers" })).not.toBeInTheDocument();
});
