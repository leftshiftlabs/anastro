import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, test, vi } from "vitest";
import type { PushStatus } from "@/lib/phone";
import { fakeApi, problem } from "@/test/fake-api";
import { PhoneNotifications } from "./phone-notifications";

const bridge = vi.hoisted(() => ({
  pushStatus: vi.fn<() => Promise<PushStatus>>(),
  enablePush: vi.fn<() => Promise<PushStatus>>(),
  openSettings: vi.fn(),
}));
vi.mock("@/lib/phone", () => ({ phone: bridge }));

const on: PushStatus = { permission: "authorized", registered: true, sent: true, error: null };

function show() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(
    <QueryClientProvider client={client}>
      <PhoneNotifications />
    </QueryClientProvider>,
  );
}

beforeEach(() => {
  bridge.pushStatus.mockReset();
  bridge.enablePush.mockReset();
  bridge.openSettings.mockReset();
});

test("not asked yet: turning notifications on asks iOS and registers", async () => {
  bridge.pushStatus.mockResolvedValueOnce({ permission: "not_determined", registered: false, sent: false });
  bridge.pushStatus.mockResolvedValue(on);
  bridge.enablePush.mockResolvedValue(on);
  fakeApi({});
  show();
  expect(await screen.findByText("Not turned on yet.")).toBeInTheDocument();
  await userEvent.setup().click(screen.getByRole("button", { name: "Turn on notifications" }));
  expect(bridge.enablePush).toHaveBeenCalledOnce();
  expect(await screen.findByText("The cluster has this phone's token.")).toBeInTheDocument();
});

test("refused: the app's page in iOS Settings", async () => {
  bridge.pushStatus.mockResolvedValue({ permission: "denied", registered: true, sent: true });
  fakeApi({});
  show();
  expect(await screen.findByText("Turned off for Anastro in iOS Settings.")).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Send a test notification" })).not.toBeInTheDocument();
  await userEvent.setup().click(screen.getByRole("button", { name: "Open iOS Settings" }));
  expect(bridge.openSettings).toHaveBeenCalledOnce();
});

test("on: a test notification reports each phone", async () => {
  bridge.pushStatus.mockResolvedValue(on);
  const api = fakeApi({
    "POST /v1/auth/devices/push/test": [
      { name: "iPhone", endpoint_id: "e1", delivered: true },
      { name: "Old iPhone", endpoint_id: "e2", delivered: false, error: "BadDeviceToken (400)" },
    ],
  });
  show();
  expect(await screen.findByText("On.")).toBeInTheDocument();
  await userEvent.setup().click(screen.getByRole("button", { name: "Send a test notification" }));
  expect(await screen.findByText("iPhone: sent · Old iPhone: not sent (BadDeviceToken (400))")).toBeInTheDocument();
  expect(api.find("POST", "/v1/auth/devices/push/test")).toHaveLength(1);
});

test("on, but the cluster has no APNs key", async () => {
  bridge.pushStatus.mockResolvedValue({ permission: "authorized", registered: true, sent: false, error: "sending the token to the cluster: timed out" });
  fakeApi({ "POST /v1/auth/devices/push/test": () => problem(503, "the cluster has no APNs key: set [push.apns] in its config") });
  show();
  expect(await screen.findByText(/the cluster doesn't have the token yet\. sending the token to the cluster: timed out/)).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Register again" })).toBeInTheDocument();
  await userEvent.setup().click(screen.getByRole("button", { name: "Send a test notification" }));
  expect(await screen.findByText(/The cluster has no APNs key, so it can't notify any phone\. Its config needs \[push\.apns\]/)).toBeInTheDocument();
});
