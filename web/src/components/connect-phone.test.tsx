import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import { invalidateSensitiveStateLeases } from "@/lib/account-generation";
import { ConnectPhone } from "./connect-phone";

const phone = vi.hoisted(() => ({
  key: vi.fn(),
  nodes: vi.fn(),
  link: vi.fn(() => "anastro://enroll#secret"),
}));
const notices = vi.hoisted(() => ({ copied: vi.fn() }));

vi.mock("@/lib/phone-link", () => ({
  newDeviceKey: phone.key,
  reachableNodes: phone.nodes,
  enrollLink: phone.link,
  qrPath: () => ({ size: 1, path: "" }),
}));
vi.mock("./ui/toast", () => ({ showCopiedNotice: notices.copied }));

type Node = { name: string; node_id: string; relay: string };

const node: Node = { name: "control", node_id: "n1", relay: "https://relay.example" };

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((yes, no) => {
    resolve = yes;
    reject = no;
  });
  return { promise, reject, resolve };
}

function enrollmentResponse(nodes: Node[] = [node]) {
  return new Response(JSON.stringify({ nodes }), { status: 200, headers: { "content-type": "application/json" } });
}

function setup(enrollment: Promise<Response> = Promise.resolve(enrollmentResponse()), beforeLinkCommit?: () => void) {
  const fetch = vi.fn((request: Request) => {
    expect(new URL(request.url).pathname).toBe("/v1/auth/devices");
    return enrollment;
  });
  vi.stubGlobal("fetch", fetch);
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const invalidate = vi.spyOn(client, "invalidateQueries");
  if (beforeLinkCommit) {
    invalidate.mockImplementation(() => {
      beforeLinkCommit();
      return Promise.resolve();
    });
  }
  const view = render(
    <QueryClientProvider client={client}>
      <ConnectPhone />
    </QueryClientProvider>,
  );
  fireEvent.click(screen.getByRole("button", { name: "Connect a device" }));
  return { fetch, invalidate, ...view };
}

function expectNoCommittedPairing(invalidate: ReturnType<typeof vi.spyOn>) {
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  expect(screen.queryByRole("link", { name: /open in the app/i })).not.toBeInTheDocument();
  expect(document.querySelector('[href*="secret"]')).toBeNull();
  expect(invalidate).not.toHaveBeenCalled();
}

function expectNoSecretOrError() {
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  expect(screen.queryByRole("link", { name: /open in the app/i })).not.toBeInTheDocument();
  expect(document.querySelector('[href*="secret"]')).toBeNull();
}

beforeEach(() => {
  phone.key.mockReset().mockResolvedValue({ seed: new Uint8Array([1]), endpointId: "endpoint" });
  phone.nodes.mockReset().mockResolvedValue([node]);
  phone.link.mockReset().mockReturnValue("anastro://enroll#secret");
  notices.copied.mockReset();
});

test("account invalidation during key generation abandons pairing", async () => {
  const key = deferred<{ seed: Uint8Array; endpointId: string }>();
  phone.key.mockReturnValue(key.promise);
  const view = setup();

  invalidateSensitiveStateLeases();
  await act(async () => key.resolve({ seed: new Uint8Array([1]), endpointId: "endpoint" }));

  expect(view.fetch).not.toHaveBeenCalled();
  expect(phone.nodes).not.toHaveBeenCalled();
  expect(phone.link).not.toHaveBeenCalled();
  expectNoCommittedPairing(view.invalidate);
});

test("account invalidation during enrollment abandons pairing", async () => {
  const enrollment = deferred<Response>();
  const view = setup(enrollment.promise);
  await waitFor(() => expect(view.fetch).toHaveBeenCalledOnce());

  invalidateSensitiveStateLeases();
  await act(async () => enrollment.resolve(enrollmentResponse()));

  expect(phone.nodes).not.toHaveBeenCalled();
  expect(phone.link).not.toHaveBeenCalled();
  expectNoCommittedPairing(view.invalidate);
});

test("account invalidation during node discovery abandons pairing", async () => {
  const nodes = deferred<Node[]>();
  phone.nodes.mockReturnValue(nodes.promise);
  const view = setup();
  await waitFor(() => expect(phone.nodes).toHaveBeenCalledOnce());

  invalidateSensitiveStateLeases();
  await act(async () => nodes.resolve([node]));

  expect(phone.link).not.toHaveBeenCalled();
  expectNoCommittedPairing(view.invalidate);
});

test("account invalidation immediately before link construction blocks the secret", async () => {
  const nodes = [node];
  vi.spyOn(nodes, "some").mockImplementation((predicate) => {
    const result = Array.prototype.some.call(nodes, predicate) as boolean;
    invalidateSensitiveStateLeases();
    return result;
  });
  phone.nodes.mockResolvedValue(nodes);
  const view = setup();
  await waitFor(() => expect(phone.nodes).toHaveBeenCalledOnce());

  expect(phone.link).not.toHaveBeenCalled();
  expectNoCommittedPairing(view.invalidate);
});

test("account invalidation immediately before cache invalidation blocks state and cache writes", async () => {
  phone.link.mockImplementation(() => {
    invalidateSensitiveStateLeases();
    return "anastro://enroll#secret";
  });
  const view = setup();
  await waitFor(() => expect(phone.link).toHaveBeenCalledOnce());

  expectNoCommittedPairing(view.invalidate);
});

test("account invalidation immediately before link commit blocks stale component state", async () => {
  const view = setup(Promise.resolve(enrollmentResponse()), invalidateSensitiveStateLeases);
  await waitFor(() => expect(view.invalidate).toHaveBeenCalledOnce());

  expect(phone.link).toHaveBeenCalledOnce();
  expectNoSecretOrError();
});

test("AccountChangedError from a rejected stale operation stays quiet", async () => {
  const key = deferred<{ seed: Uint8Array; endpointId: string }>();
  phone.key.mockReturnValue(key.promise);
  const view = setup();

  invalidateSensitiveStateLeases();
  await act(async () => key.reject(new Error("browser key failure")));

  expectNoCommittedPairing(view.invalidate);
});

test("unmount during node discovery abandons every component effect", async () => {
  const nodes = deferred<Node[]>();
  phone.nodes.mockReturnValue(nodes.promise);
  const view = setup();
  await waitFor(() => expect(phone.nodes).toHaveBeenCalledOnce());

  view.unmount();
  await act(async () => nodes.resolve([node]));

  expect(phone.link).not.toHaveBeenCalled();
  expect(view.invalidate).not.toHaveBeenCalled();
  expect(notices.copied).not.toHaveBeenCalled();
});

test("successful pairing publishes its link and refreshes devices", async () => {
  const view = setup();

  const link = await screen.findByRole("link", { name: /open in the app/i });
  expect(link).toHaveAttribute("href", "anastro://enroll#secret");
  expect(phone.link).toHaveBeenCalledWith(new Uint8Array([1]), "cluster", [node]);
  expect(view.invalidate).toHaveBeenCalledOnce();
  expect(view.invalidate).toHaveBeenCalledWith({ queryKey: ["devices"] });
});

test("current-account pairing errors remain visible", async () => {
  phone.key.mockRejectedValue(new Error("key generation failed"));
  const view = setup();

  expect(await screen.findByRole("alert")).toHaveTextContent("Couldn't make a code: key generation failed");
  expect(view.invalidate).not.toHaveBeenCalled();
});

test("a ready link cannot be copied after its account lease changes", async () => {
  const writeText = vi.fn(async () => undefined);
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
  setup();
  await screen.findByRole("link", { name: /open in the app/i });

  invalidateSensitiveStateLeases();
  fireEvent.click(screen.getByRole("button", { name: "Copy link" }));

  expect(writeText).not.toHaveBeenCalled();
  expect(notices.copied).not.toHaveBeenCalled();
});

test("account invalidation during clipboard completion suppresses stale copy state", async () => {
  const clipboard = deferred<void>();
  const writeText = vi.fn(() => clipboard.promise);
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
  setup();
  await screen.findByRole("link", { name: /open in the app/i });
  fireEvent.click(screen.getByRole("button", { name: "Copy link" }));
  expect(writeText).toHaveBeenCalledWith("anastro://enroll#secret");

  invalidateSensitiveStateLeases();
  await act(async () => clipboard.resolve());

  expect(notices.copied).not.toHaveBeenCalled();
});

test("unmount during clipboard completion suppresses stale copy state", async () => {
  const clipboard = deferred<void>();
  const writeText = vi.fn(() => clipboard.promise);
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
  const view = setup();
  await screen.findByRole("link", { name: /open in the app/i });
  fireEvent.click(screen.getByRole("button", { name: "Copy link" }));

  view.unmount();
  await act(async () => clipboard.resolve());

  expect(notices.copied).not.toHaveBeenCalled();
});

test("current pairing links still copy successfully", async () => {
  const writeText = vi.fn(async () => undefined);
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
  setup();
  await screen.findByRole("link", { name: /open in the app/i });

  fireEvent.click(screen.getByRole("button", { name: "Copy link" }));

  await waitFor(() => expect(notices.copied).toHaveBeenCalledWith("Sign-in link"));
  expect(writeText).toHaveBeenCalledWith("anastro://enroll#secret");
});
