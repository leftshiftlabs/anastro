import { expect, test, vi } from "vitest";
import { TerminalMetadata } from "./metadata";

test("reads shell titles and process names across byte and VT boundaries", () => {
  const osc = vi.fn();
  const metadata = new TerminalMetadata(osc);
  const bytes = new TextEncoder().encode("prompt\x1b]2;/workspace/界🙂\x1b\\\x1b]6973;vim\x07\x1b]6973;\x07");
  for (const byte of bytes) metadata.write(new Uint8Array([byte]));
  expect(osc.mock.calls).toEqual([[2, "/workspace/界🙂"], [6973, "vim"], [6973, ""]]);
});

test("ignores cancelled, oversized, and embedded OSCs and resumes at the next title", () => {
  const osc = vi.fn();
  const metadata = new TerminalMetadata(osc);
  metadata.write("\x1b]2;cancelled\x18\x07");
  metadata.write(`\x1b]2;${"x".repeat(10_000)}\x07`);
  metadata.write("\x1bP\x1b]6973;fake\x07\x1b\\");
  metadata.write("\x1b]52;clipboard\x07\x1b]0;bash\x07");
  expect(osc.mock.calls).toEqual([[0, "bash"]]);
});
