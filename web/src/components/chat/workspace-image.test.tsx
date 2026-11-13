import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, test, vi } from "vitest";
import { useUi } from "@/lib/store";
import { Markdown } from "./markdown";
import { workspaceImagePath } from "./workspace-image";

test("workspace image paths cannot turn into host API requests or escape the snapshot", () => {
  expect(workspaceImagePath("/workspace/images/board.png")).toBe("images/board.png");
  expect(workspaceImagePath("./images/board.svg")).toBe("images/board.svg");
  for (const src of ["/v1/private.png", "../private.png", "/workspace/%2e%2e/private.png", "//other.dev/a.png", "file:///tmp/a.png", "/tmp/a.png", "a.txt", "%zz.png"]) expect(workspaceImagePath(src)).toBeUndefined();
});

test("workspace images use one machine's authenticated snapshot, share a gallery and release blob URLs", async () => {
  useUi.setState({ thread: "t", inspector: { tab: null } });
  const create = vi.fn().mockReturnValueOnce("blob:board").mockReturnValueOnce("blob:layers");
  const revoke = vi.fn();
  vi.stubGlobal("URL", class extends URL { static createObjectURL = create; static revokeObjectURL = revoke; });
  const requested: URL[] = [];
  const machine = { id: "m1", name: "board", head: "snapshot-1", thread: "t", state: "running" };
  vi.stubGlobal("fetch", vi.fn(async (request: Request) => {
    const url = new URL(request.url);
    requested.push(url);
    return Response.json(url.pathname.endsWith("/files") ? { kind: "file", content: "aGVsbG8=", truncated: false } : url.pathname.endsWith("/m1") ? machine : [machine]);
  }));
  const { unmount } = render(<QueryClientProvider client={new QueryClient()}><Markdown text={"![Board](/workspace/board.png)\n\n![Layers](layers.png)"} /></QueryClientProvider>);
  fireEvent.click(await screen.findByRole("button", { name: "Preview Board" }));
  expect(await screen.findByRole("button", { name: "Next media" })).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Next media" }));
  expect(screen.getByRole("dialog")).toHaveTextContent("Layers");
  const files = requested.filter((u) => u.pathname.endsWith("/files"));
  expect(files).toHaveLength(2);
  expect(files.map((u) => u.searchParams.get("fs_id"))).toEqual(["snapshot-1", "snapshot-1"]);
  expect(files.map((u) => u.searchParams.get("path"))).toEqual(["board.png", "layers.png"]);
  unmount();
  await waitFor(() => expect(revoke.mock.calls.flat().sort()).toEqual(["blob:board", "blob:layers"]));
});
