import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render as renderInto, screen, within } from "@testing-library/react";
import type { ReactNode } from "react";
import { beforeEach, expect, test, vi } from "vitest";
import { MENTION_TYPE } from "@/lib/chat-context";
import { clearSensitiveAccountState } from "@/lib/account-storage";
import { MAX_PROMPT_CHARS, PASTE_AS_FILE_BYTES } from "@/lib/composer";
import { useVoice } from "@/lib/dictation";
import { useDrafts } from "@/lib/drafts";
import { useUi } from "@/lib/store";
import { fakeApi, machine, thread } from "@/test/fake-api";
import { attachFiles, ChatDropZone, Composer } from "./composer";

beforeEach(() => {
  useUi.setState({ drafts: {} });
  useDrafts.setState({ files: {}, stash: [] });
});

const render = (ui: ReactNode) =>
  renderInto(ui, { wrapper: ({ children }) => <QueryClientProvider client={new QueryClient()}>{children}</QueryClientProvider> });

/** Type into the composer, the caret after what's typed. */
const type = (input: HTMLTextAreaElement, value: string) => fireEvent.change(input, { target: { value, selectionStart: value.length, selectionEnd: value.length } });

function composer(props: Partial<Parameters<typeof Composer>[0]> = {}) {
  const onSend = vi.fn(async () => {});
  render(<Composer draftKey="t1" onSend={onSend} {...props} />);
  return { onSend, input: screen.getByLabelText("Message") as HTMLTextAreaElement };
}

test("↑ and ↓ recall the prompts you sent", () => {
  const { input } = composer({ history: ["first", "second"] });
  fireEvent.keyDown(input, { key: "ArrowUp" });
  expect(input.value).toBe("second");
  fireEvent.keyDown(input, { key: "ArrowUp" });
  expect(input.value).toBe("first");
  fireEvent.keyDown(input, { key: "ArrowDown" });
  expect(input.value).toBe("second");
  fireEvent.keyDown(input, { key: "ArrowDown" });
  expect(input.value).toBe("");
});

test("Shift+Enter continues a list and Tab indents it; Enter still sends", async () => {
  useUi.getState().setDraft("t1", "- one");
  const { input, onSend } = composer();
  input.setSelectionRange(5, 5);
  fireEvent.keyDown(input, { key: "Enter", shiftKey: true });
  expect(input.value).toBe("- one\n- ");
  expect(input.selectionStart).toBe(8);
  fireEvent.keyDown(input, { key: "Tab" });
  expect(input.value).toBe("- one\n  - ");
  expect(input.selectionStart).toBe(10);
  fireEvent.keyDown(input, { key: "Enter" });
  expect(onSend).toHaveBeenCalledWith(expect.objectContaining({ text: "- one\n  -" }));
});

test("the message box keeps the caret through a send, to type the next one", async () => {
  let done = () => {};
  const { input } = composer({ onSend: vi.fn(() => new Promise<void>((r) => (done = r))) });
  input.focus();
  type(input, "hello");
  fireEvent.keyDown(input, { key: "Enter" });
  expect(input).toHaveFocus();
  expect(input).toHaveAttribute("aria-busy", "true");
  await act(async () => done());
  expect(input).toHaveFocus();
  expect(input).not.toHaveAttribute("aria-busy", "true");
});

test("a send failure after logout cannot restore the prior account's draft", async () => {
  let fail = (_error: Error) => {};
  useUi.getState().setDraft("t1", "private prompt");
  useDrafts.getState().setFiles("t1", [{ name: "private.txt", media_type: "text/plain", data: "cHJpdmF0ZQ==" }]);
  const { input } = composer({ onSend: vi.fn(() => new Promise<void>((_resolve, reject) => (fail = reject))) });
  fireEvent.keyDown(input, { key: "Enter" });
  clearSensitiveAccountState();
  await act(async () => fail(new Error("session ended")));
  expect(useUi.getState().drafts).toEqual({});
  expect(useDrafts.getState().files).toEqual({});
});

test("an attachment read finishing after logout is discarded", async () => {
  let finish = () => {};
  vi.stubGlobal(
    "FileReader",
    class {
      result: string | null = null;
      error: DOMException | null = null;
      onload: (() => void) | null = null;
      onerror: (() => void) | null = null;
      readAsDataURL() {
        finish = () => {
          this.result = "data:text/plain;base64,c2VjcmV0";
          this.onload?.();
        };
      }
    },
  );
  const pending = attachFiles("t1", [new File(["secret"], "secret.txt", { type: "text/plain" })]);
  clearSensitiveAccountState();
  finish();
  await expect(pending).resolves.toMatch(/discarded/);
  expect(useDrafts.getState().files).toEqual({});
});

test("while an approval waits, Enter steers even when follow-ups queue", () => {
  useUi.setState({ followUp: "queue" });
  useUi.getState().setDraft("t1", "use pnpm instead");
  const { input, onSend } = composer({ running: true, approving: true });
  expect(screen.getByLabelText("Steer message")).toBeTruthy();
  fireEvent.keyDown(input, { key: "Enter" });
  expect(onSend).toHaveBeenCalledWith(expect.objectContaining({ text: "use pnpm instead", mode: "steer" }));
  useUi.setState({ followUp: "steer" });
});

test("a draft keeps its files while you're on another thread", async () => {
  const { input } = composer();
  const file = new File(["hello"], "notes.txt", { type: "text/plain" });
  fireEvent.paste(input, { clipboardData: { files: [file], getData: () => "" } });
  expect(await screen.findByText("notes.txt")).toBeTruthy();
  cleanup();
  render(<Composer draftKey="t2" onSend={vi.fn()} />);
  expect(screen.queryByText("notes.txt")).toBeNull();
  cleanup();
  render(<Composer draftKey="t1" onSend={vi.fn()} />);
  expect(screen.getByText("notes.txt")).toBeTruthy();
  expect(useDrafts.getState().files.t1).toEqual([{ name: "notes.txt", media_type: "text/plain", data: btoa("hello") }]);
});

test("files dropped anywhere on the chat go in the draft", async () => {
  render(
    <ChatDropZone draftKey="t1">
      <p>timeline</p>
      <Composer draftKey="t1" onSend={vi.fn()} />
    </ChatDropZone>,
  );
  const file = new File(["png"], "shot.png", { type: "image/png" });
  const dataTransfer = { types: ["Files"], files: [file], dropEffect: "none" };
  fireEvent.dragEnter(screen.getByText("timeline"), { dataTransfer });
  expect(screen.getByRole("status").textContent).toBe("Drop files to attach");
  fireEvent.drop(screen.getByText("timeline"), { dataTransfer });
  expect(screen.queryByRole("status")).toBeNull();
  expect(await screen.findByAltText("shot.png")).toBeTruthy();
});

test("a file dragged from the Files tab drops in as a mention", () => {
  useUi.setState({ drafts: { t1: "See" } });
  render(
    <ChatDropZone draftKey="t1">
      <p>timeline</p>
      <Composer draftKey="t1" onSend={vi.fn()} />
    </ChatDropZone>,
  );
  const dataTransfer = { types: [MENTION_TYPE], getData: (t: string) => (t === MENTION_TYPE ? "[a.ts](src/a.ts)" : ""), dropEffect: "none" };
  fireEvent.dragEnter(screen.getByText("timeline"), { dataTransfer });
  expect(screen.getByRole("status").textContent).toBe("Drop to mention in chat");
  fireEvent.dragOver(screen.getByText("timeline"), { dataTransfer });
  expect(dataTransfer.dropEffect).toBe("move");
  fireEvent.drop(screen.getByText("timeline"), { dataTransfer });
  expect(screen.queryByRole("status")).toBeNull();
  expect(screen.getByLabelText<HTMLTextAreaElement>("Message").value).toBe("See [a.ts](src/a.ts) ");
});

test("context in the draft shows as chips over its text, each taken out by its ×", () => {
  useUi.setState({ drafts: { t1: "Why?\n\nTerminal 1 lines 3-4:\n```\n$ make\nerror\n```\nAnd\n\n> Assistant quote:\n> Use a map.\n" } });
  const { input, onSend } = composer();
  const chips = screen.getByLabelText("Context in this message");
  expect(within(chips).getAllByRole("button", { name: /Show details/ }).map((b) => b.textContent)).toEqual(["Terminal 1 L3-4", "Use a map."]);
  fireEvent.click(within(chips).getByRole("button", { name: "Remove Terminal 1 L3-4" }));
  expect(input.value).toBe("Why?\n\nAnd\n\n> Assistant quote:\n> Use a map.\n");
  fireEvent.click(within(chips).getByRole("button", { name: "Remove Use a map." }));
  expect(input.value).toBe("Why?\n\nAnd");
  expect(screen.queryByLabelText("Context in this message")).toBeNull();
  // What's sent is the text, context and all.
  fireEvent.keyDown(input, { key: "Enter" });
  expect(onSend).toHaveBeenCalledWith(expect.objectContaining({ text: "Why?\n\nAnd" }));
});

test("a long paste goes in as a file, unless pasted as text", async () => {
  const { input } = composer();
  const long = "x".repeat(PASTE_AS_FILE_BYTES);
  fireEvent.paste(input, { clipboardData: { files: [], getData: () => long } });
  expect(await screen.findByText("pasted-text.txt")).toBeTruthy();

  // Ctrl+Shift+V off a Mac: the paste that follows goes into the text.
  fireEvent.keyDown(input, { key: "V", shiftKey: true, ctrlKey: true });
  expect(fireEvent.paste(input, { clipboardData: { files: [], getData: () => long } })).toBe(true);
  expect(useDrafts.getState().files.t1).toHaveLength(1);
  // Only that one.
  expect(fireEvent.paste(input, { clipboardData: { files: [], getData: () => long } })).toBe(false);
  expect(await screen.findByText("pasted-text-2.txt")).toBeTruthy();
});

test("Ctrl+S stashes the draft, and brings it back into another thread", async () => {
  useUi.getState().setDraft("t1", "half a thought");
  useDrafts.getState().setFiles("t1", [{ name: "a.txt", media_type: "text/plain", data: "YQ==" }]);
  const { input } = composer();
  fireEvent.keyDown(input, { key: "s", ctrlKey: true });
  expect(input.value).toBe("");
  expect(useDrafts.getState().files.t1).toBeUndefined();
  expect(screen.getByRole("button", { name: "Stashed prompts: 1. Open stash." })).toBeTruthy();

  // A second one, so the shortcut opens the stash rather than restoring.
  fireEvent.change(input, { target: { value: "another" } });
  fireEvent.keyDown(input, { key: "s", ctrlKey: true });
  cleanup();
  useUi.getState().setDraft("t2", "mine");
  render(<Composer draftKey="t2" onSend={vi.fn()} />);
  const other = screen.getByLabelText("Message") as HTMLTextAreaElement;
  fireEvent.click(screen.getByRole("button", { name: "Stashed prompts: 2. Open stash." }));
  const list = screen.getByRole("list", { name: "Stashed prompts" });
  expect(within(list).getAllByRole("button", { name: /^Restore/ }).map((b) => b.textContent)).toEqual(["another", "half a thought"]);
  fireEvent.keyDown(other, { key: "ArrowDown" });
  fireEvent.keyDown(other, { key: "Enter" });
  expect(other.value).toBe("mine\n\nhalf a thought");
  expect(useDrafts.getState().files.t2.map((f) => f.name)).toEqual(["a.txt"]);
  expect(screen.queryByRole("list", { name: "Stashed prompts" })).toBeNull();

  // With one left and an empty composer, the shortcut brings it back.
  fireEvent.change(other, { target: { value: "" } });
  act(() => useDrafts.getState().setFiles("t2", []));
  fireEvent.keyDown(other, { key: "s", ctrlKey: true });
  expect(other.value).toBe("another");
  expect(useDrafts.getState().stash).toEqual([]);
});

test("Ctrl+S in a file being edited is the file's, not the stash's", () => {
  useUi.getState().setDraft("t1", "half a thought");
  composer();
  const editor = document.createElement("div");
  editor.setAttribute("data-file-editor", "");
  const box = editor.appendChild(document.createElement("div"));
  document.body.appendChild(editor);
  fireEvent.keyDown(box, { key: "s", ctrlKey: true });
  expect(useUi.getState().drafts.t1).toBe("half a thought");
  expect(useDrafts.getState().stash).toEqual([]);
  editor.remove();
});

/** The browser's speech recognition, driven by the test. */
class FakeSpeech {
  static last: FakeSpeech | undefined;
  lang = "";
  continuous = false;
  interimResults = false;
  started = false;
  onresult: ((e: unknown) => void) | null = null;
  onerror: ((e: { error: string }) => void) | null = null;
  onend: (() => void) | null = null;
  constructor() {
    FakeSpeech.last = this;
  }
  start() {
    this.started = true;
  }
  stop() {
    this.onend?.();
  }
  abort() {
    this.onend?.();
  }
  hear(...results: [string, boolean][]) {
    act(() => this.onresult?.({ results: results.map(([transcript, isFinal]) => ({ isFinal, 0: { transcript } })) }));
  }
}

test("without speech recognition in the browser there's no dictation", () => {
  composer();
  expect(screen.queryByRole("button", { name: "Start voice input" })).toBeNull();
});

test("dictation puts what's heard at the caret when finished, and nothing when cancelled", () => {
  vi.stubGlobal("webkitSpeechRecognition", FakeSpeech);
  try {
    useVoice.setState({ lang: "de-DE" });
    useUi.getState().setDraft("t1", "fix the bug");
    const { input } = composer();
    input.focus();
    input.setSelectionRange(3, 3);
    fireEvent.click(screen.getByRole("button", { name: "Start voice input" }));
    const speech = FakeSpeech.last!;
    expect([speech.started, speech.lang, speech.continuous, speech.interimResults]).toEqual([true, "de-DE", true, true]);
    speech.hear(["in", false]);
    expect(screen.getByRole("status")).toHaveTextContent("in");
    speech.hear(["in auth", true]);
    fireEvent.click(screen.getByRole("button", { name: "Finish voice input" }));
    expect(input.value).toBe("fix in auth the bug");
    expect(input.selectionStart).toBe(11);
    expect(screen.getByRole("button", { name: "Start voice input" })).toBeTruthy();

    // mod+Shift+D starts and finishes it; Escape in the composer drops it.
    fireEvent.keyDown(input, { key: "D", code: "KeyD", ctrlKey: true, metaKey: true, shiftKey: true });
    FakeSpeech.last!.hear(["never mind", true]);
    fireEvent.keyDown(input, { key: "Escape" });
    expect(input.value).toBe("fix in auth the bug");
    fireEvent.keyDown(input, { key: "D", code: "KeyD", ctrlKey: true, metaKey: true, shiftKey: true });
    FakeSpeech.last!.hear(["Thanks.", true]);
    fireEvent.keyDown(input, { key: "D", code: "KeyD", ctrlKey: true, metaKey: true, shiftKey: true });
    expect(input.value).toBe("fix in auth Thanks. the bug");
  } finally {
    vi.unstubAllGlobals();
    useVoice.setState({ lang: "" });
  }
});

test("a prompt over the limit isn't sent, and says so until it fits", () => {
  useUi.getState().setDraft("t1", "x".repeat(MAX_PROMPT_CHARS + 2));
  const { input, onSend } = composer();
  fireEvent.keyDown(input, { key: "Enter" });
  expect(onSend).not.toHaveBeenCalled();
  expect(screen.getByRole("alert").textContent).toMatch(/^Prompt is 2 characters over/);
  fireEvent.change(input, { target: { value: "x".repeat(MAX_PROMPT_CHARS + 1) } });
  expect(screen.getByRole("alert").textContent).toMatch(/^Prompt is 1 character over/);
  fireEvent.change(input, { target: { value: "short" } });
  expect(screen.queryByRole("alert")).toBeNull();
  fireEvent.keyDown(input, { key: "Enter" });
  expect(onSend).toHaveBeenCalled();
});

test("PageUp and PageDown go to the timeline", () => {
  const onPageScroll = vi.fn();
  const { input } = composer({ onPageScroll });
  fireEvent.keyDown(input, { key: "PageUp" });
  fireEvent.keyDown(input, { key: "PageDown", shiftKey: true });
  fireEvent.keyDown(input, { key: "PageDown" });
  expect(onPageScroll.mock.calls).toEqual([["PageUp"], ["PageDown"]]);
});

test("↑ leaves a draft of yours alone", () => {
  useUi.getState().setDraft("t1", "my draft");
  const { input } = composer({ history: ["first"] });
  input.setSelectionRange(0, 0);
  fireEvent.keyDown(input, { key: "ArrowUp" });
  expect(input.value).toBe("my draft");
});

function mentionApi() {
  const dir = (entries: { name: string; kind: "file" | "dir" }[]) => ({
    fs_id: "fs1",
    kind: "dir",
    mode: 0o755,
    mtime: "2026-01-01T00:00:00Z",
    path: "",
    size: 0,
    entries: entries.map((e) => ({ ...e, size: 1 })),
  });
  return fakeApi({
    "GET /v1/threads": [
      thread({ id: "t1", title: "Fix flaky auth test" }).thread,
      thread({ id: "t2", title: "Auth flake, again" }).thread,
      thread({ id: "t3", title: "Deploy" }).thread,
    ],
    "GET /v1/machines/:id/files": (c: { query: URLSearchParams }) =>
      c.query.get("search")
        ? dir([
            { name: "docs/auth.md", kind: "file" },
            { name: "src/auth.ts", kind: "file" },
          ])
        : dir([
            { name: "README.md", kind: "file" },
            { name: "src", kind: "dir" },
          ]),
  });
}

const mentions = { project: "p1", thread: "t1", machines: [machine({ head: "fs1", workspace: "w1" })] };

test("@ mentions a file on the thread's machine, searched on its host: ↑↓ move, Enter picks", async () => {
  const api = mentionApi();
  const { input, onSend } = composer({ mentions });
  type(input, "See @");
  const top = await screen.findByRole("listbox", { name: "Files, threads and machines" });
  expect(await within(top).findAllByRole("option")).toHaveLength(2);
  expect(within(top).getAllByRole("option").map((o) => o.textContent)).toEqual(["README.md", "src"]);

  type(input, "See @auth");
  // Threads by title, this one left out, the thread's machines, then the files.
  await screen.findByText("auth.ts");
  const list = screen.getByRole("listbox", { name: "Files, threads and machines" });
  expect(within(list).getAllByRole("option").map((o) => o.textContent)).toEqual(["Auth flake, againThread", "auth-reproMachine", "auth.mddocs", "auth.tssrc"]);
  expect(api.calls.some((c) => c.query.get("search") === "auth" && c.query.get("fs_id") === "fs1")).toBe(true);
  expect(within(list).getAllByRole("option")[0]).toHaveAttribute("aria-selected", "true");
  fireEvent.keyDown(input, { key: "ArrowDown" });
  fireEvent.keyDown(input, { key: "ArrowDown" });
  fireEvent.keyDown(input, { key: "ArrowDown" });
  expect(input.getAttribute("aria-activedescendant")).toBe(within(list).getAllByRole("option")[3].id);
  fireEvent.keyDown(input, { key: "Enter" });
  expect(input.value).toBe("See [auth.ts](src/auth.ts) ");
  expect(onSend).not.toHaveBeenCalled();
  expect(screen.queryByRole("listbox")).toBeNull();
  // It shows in the chips, where its × takes it out.
  const chips = screen.getByLabelText("Context in this message");
  expect(within(chips).getByRole("button", { name: "File src/auth.ts" })).toBeTruthy();
  fireEvent.click(within(chips).getByRole("button", { name: "Remove auth.ts" }));
  expect(input.value).toBe("See ");
});

test("@ mentions a thread in the project as a link to it; Escape closes the menu for that word", async () => {
  mentionApi();
  const { input, onSend } = composer({ mentions });
  type(input, "Like @flake");
  fireEvent.click((await screen.findByText("Auth flake, again")).closest("[role=option]")!);
  expect(input.value).toBe(`Like [Auth flake, again](${window.location.origin}/projects/p1/threads/t2) `);
  expect(within(screen.getByLabelText("Context in this message")).getByRole("button", { name: "Thread Auth flake, again" })).toBeTruthy();

  type(input, "@dep");
  await screen.findByText("Deploy");
  fireEvent.keyDown(input, { key: "Escape" });
  expect(screen.queryByRole("listbox")).toBeNull();
  type(input, "@depl");
  expect(screen.queryByRole("listbox")).toBeNull();
  fireEvent.keyDown(input, { key: "Enter" });
  expect(onSend).toHaveBeenCalledWith(expect.objectContaining({ text: "@depl" }));
});

const commandNames = () => within(screen.getByRole("listbox", { name: "Commands" })).getAllByRole("option").map((o) => /^\/[a-z]+/.exec(o.textContent ?? "")?.[0]);

test("/ lists the commands, filtered as you type; Enter or Tab runs one, Escape closes the menu", () => {
  const onCompact = vi.fn();
  const onNewThread = vi.fn();
  const { input, onSend } = composer({
    context: { usage: { used: 1000, max: 10_000 }, onCompact },
    onNewThread,
  });
  type(input, "/");
  expect(commandNames()).toEqual(["/compact", "/new"]);
  type(input, "/co");
  expect(commandNames()[0]).toBe("/compact");
  fireEvent.keyDown(input, { key: "Enter" });
  expect(onCompact).toHaveBeenCalledTimes(1);
  expect(input.value).toBe("");

  // The rest of the message stays.
  type(input, "/comp fix it");
  input.setSelectionRange(5, 5);
  fireEvent.select(input);
  fireEvent.keyDown(input, { key: "Tab" });
  expect(onCompact).toHaveBeenCalledTimes(2);
  expect(input.value).toBe("fix it");

  type(input, "/new");
  fireEvent.keyDown(input, { key: "Enter" });
  expect(onNewThread).toHaveBeenCalledTimes(1);

  // `/compact` and `/new` only start a message; with no match, Enter sends.
  type(input, "then /comp");
  expect(screen.getByText("No matching command.")).toBeTruthy();
  fireEvent.keyDown(input, { key: "Enter" });
  expect(onSend).toHaveBeenCalledWith(expect.objectContaining({ text: "then /comp" }));

  type(input, "/ne");
  fireEvent.keyDown(input, { key: "Escape" });
  expect(screen.queryByRole("listbox")).toBeNull();
  expect(onNewThread).toHaveBeenCalledTimes(1);
});

test("a command that can't run now says why, and isn't run", () => {
  const onCompact = vi.fn();
  const { input } = composer({ context: { usage: { used: 1000, max: 10_000 }, onCompact, compactDisabledReason: "Compacting now" } });
  type(input, "/compact");
  const option = within(screen.getByRole("listbox", { name: "Commands" })).getByRole("option");
  expect(option).toHaveAttribute("aria-disabled", "true");
  expect(option.textContent).toBe("/compactCompacting now");
  fireEvent.keyDown(input, { key: "Enter" });
  expect(onCompact).not.toHaveBeenCalled();
  expect(input.value).toBe("/compact");
});

test("a paste with nothing to take it goes to the composer: text at the end, files attached; not one into a field", async () => {
  useUi.getState().setDraft("t1", "see");
  const { input } = composer();
  input.blur();
  fireEvent.paste(document.body, { clipboardData: { files: [], getData: () => " this" } });
  expect(input.value).toBe("see this");
  expect(document.activeElement).toBe(input);
  const file = new File(["hello"], "notes.txt", { type: "text/plain" });
  fireEvent.paste(document.body, { clipboardData: { files: [file], getData: () => "" } });
  expect(await screen.findByText("notes.txt")).toBeTruthy();

  const other = document.createElement("input");
  document.body.append(other);
  fireEvent.paste(other, { clipboardData: { files: [], getData: () => "elsewhere" } });
  expect(input.value).toBe("see this");
  other.remove();
});

test("attachments preview: images full size, text files highlighted; past the first few, +N more", async () => {
  const image = (n: number) => ({ name: `shot-${n}.png`, media_type: "image/png", data: "AA" });
  useDrafts.getState().setFiles("t1", [{ name: "notes.md", media_type: "text/markdown", data: btoa("# hi") }, ...[1, 2, 3, 4, 5, 6].map(image)]);
  composer();
  expect(screen.queryByRole("button", { name: "Preview shot-6.png" })).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Show 2 more attachments" }));
  expect(screen.getByRole("button", { name: "Preview shot-6.png" })).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Preview shot-2.png" }));
  expect(within(await screen.findByRole("dialog")).getByText("shot-2.png (2/6)")).toBeInTheDocument();
  fireEvent.keyDown(screen.getByRole("dialog"), { key: "Escape" });
  fireEvent.click(screen.getByRole("button", { name: "Preview notes.md" }));
  expect(await screen.findByText(/# hi/)).toBeInTheDocument();
});

test("@ mentions one of the thread's machines by name, as a chip the agent reads as its name", async () => {
  mentionApi();
  const { input } = composer({ mentions });
  type(input, "On @repro");
  fireEvent.click((await screen.findByText("auth-repro")).closest("[role=option]")!);
  expect(input.value).toBe("On [auth-repro](machine:auth-repro) ");
  const chips = screen.getByLabelText("Context in this message");
  expect(within(chips).getByRole("button", { name: "Machine, auth-repro" })).toBeTruthy();
  // Bare @ stays a file picker.
  type(input, "@");
  expect(await screen.findByText("README.md")).toBeTruthy();
  expect(screen.queryByText("Machine")).toBeNull();
});

test("⌘⇧. and ⌘⇧, step the effort through the model's", async () => {
  fakeApi({
    "GET /v1/inference/models": {
      data: [{ id: "gpt-5", account: "a1", account_kind: "openai", owned_by: "openai", capabilities: { efforts: ["low", "medium", "high"], default_effort: "medium" } }],
    },
  });
  const onTraits = vi.fn();
  composer({ model: "gpt-5", onModel: () => {}, traits: { effort: null, fast: false }, onTraits });
  await screen.findByRole("button", { name: "Medium" });
  const mac = /Mac|iPhone|iPad/.test(navigator.platform);
  fireEvent.keyDown(window, { code: "Period", key: ">", shiftKey: true, metaKey: mac, ctrlKey: !mac });
  expect(onTraits).toHaveBeenLastCalledWith({ effort: "high", fast: false });
  fireEvent.keyDown(window, { code: "Comma", key: "<", shiftKey: true, metaKey: mac, ctrlKey: !mac });
  expect(onTraits).toHaveBeenLastCalledWith({ effort: "low", fast: false });
});
