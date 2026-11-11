import { expect, test } from "vitest";
import { PROMPT_LINK_MAX, parsePromptLink, promptLink, sanitizePrompt } from "./prompt-links";

test("a prompt link carries the prompt and the project, and reads back", () => {
  const link = promptLink("https://anastro.dev", "Fix the flaky test\n- in auth", "p1")!;
  expect(link).toBe("https://anastro.dev/new?prompt=Fix+the+flaky+test%0A-+in+auth&project=p1");
  expect(parsePromptLink(new URL(link).search)).toEqual({ ok: true, link: { prompt: "Fix the flaky test\n- in auth", hidden: 0, project: "p1" } });
  expect(promptLink("https://anastro.dev", "   ")).toBeNull();
  expect(promptLink("https://anastro.dev", "x".repeat(PROMPT_LINK_MAX + 1))).toBeNull();
});

test("hidden characters come out of a linked prompt; one of only them, or too long, isn't opened", () => {
  const zw = String.fromCharCode(0x200b);
  expect(sanitizePrompt(`do${zw} this${String.fromCharCode(0x202e)}`)).toEqual({ text: "do this", hidden: 2 });
  expect(parsePromptLink(`?prompt=${encodeURIComponent(zw + zw)}`)).toMatchObject({ ok: false, error: expect.stringMatching(/hidden characters/) });
  expect(parsePromptLink(`?prompt=${"x".repeat(PROMPT_LINK_MAX + 1)}`)).toMatchObject({ ok: false, error: expect.stringMatching(/longer than/) });
  expect(parsePromptLink("?project=p1")).toEqual({ ok: false, error: "This link has no prompt." });
});
