import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { beforeEach, expect, test } from "vitest";
import type { LinearWorkspace } from "@/api/types";
import { useUi } from "@/lib/store";
import { fakeApi, renderApp, signedIn } from "@/test/fake-api";

beforeEach(() => {
  useUi.setState({ org: "o2" });
});

const workspace = (over: Partial<LinearWorkspace> = {}): LinearWorkspace => ({
  id: "w1",
  name: "Acme",
  url_key: "acme",
  client_id: "lin-client",
  webhook: "registered",
  webhook_url: "https://hooks.example.com/hooks/linear",
  connected_by: "frank",
  connected_at: "2026-11-01T00:00:00Z",
  ...over,
});

test("Settings → Linear connects a workspace, and takes a hand-made webhook's secret", async () => {
  const api = fakeApi({
    ...signedIn,
    "GET /v1/orgs/:org/linear": [workspace({ webhook: "none" })],
    "POST /v1/orgs/:org/linear": workspace({ id: "w2", name: "Beta" }),
    "PUT /v1/orgs/:org/linear/:workspace/webhook": workspace({ webhook: "manual" }),
  });
  renderApp("/settings/linear");
  expect(await screen.findByText(/No webhook yet: sources poll every five minutes/)).toBeInTheDocument();
  expect(screen.getByText("https://hooks.example.com/hooks/linear")).toBeInTheDocument();
  fireEvent.change(screen.getByLabelText("Acme webhook signing secret"), { target: { value: "lin-hook" } });
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(api.find("PUT", "/v1/orgs/o2/linear/w1/webhook")).toHaveLength(1));
  expect(api.find("PUT", "/v1/orgs/o2/linear/w1/webhook")[0].body).toEqual({ secret: "lin-hook" });

  fireEvent.change(screen.getByRole("textbox", { name: "Client ID" }), { target: { value: " lin-client " } });
  fireEvent.change(screen.getByLabelText("Client secret"), { target: { value: "lin-secret" } });
  fireEvent.click(screen.getByRole("button", { name: /Connect/ }));
  await waitFor(() => expect(api.find("POST", "/v1/orgs/o2/linear")).toHaveLength(1));
  expect(api.find("POST", "/v1/orgs/o2/linear")[0].body).toEqual({ client_id: "lin-client", client_secret: "lin-secret" });
  expect(within(document.body).getByText("Connected Beta.")).toBeInTheDocument();
});
