import { act, render, screen } from "@testing-library/react";
import { expect, test, vi } from "vitest";
import { useUi } from "@/lib/store";
import { Markdown } from "./markdown";

const getSharedHighlighter = vi.hoisted(() =>
  vi.fn(async ({ langs }: { langs: string[] }) => {
    if (langs[0] === "nope") throw new Error("no grammar");
    return {
      codeToHtml: (code: string, o: { lang: string; theme: string }) => {
        if (o.lang === "nope") throw new Error("not loaded");
        return `<pre class="diffs"><code data-lang="${o.lang}" data-theme="${o.theme}">${code}</code></pre>`;
      },
    };
  }),
);
vi.mock("@pierre/diffs", async (original) => ({ ...(await original<object>()), getSharedHighlighter }));

test("code blocks are highlighted in the theme's colors, once the highlighter loads", async () => {
  const { container } = render(<Markdown text={"```ts\nconst a = 1;\n```\n\n```nope\nx\n```"} />);
  const code = await screen.findByText("const a = 1;", { selector: "code[data-lang]" });
  expect(code).toHaveAttribute("data-lang", "ts");
  expect(code).toHaveAttribute("data-theme", "pierre-dark");
  expect(getSharedHighlighter).toHaveBeenCalledWith(
    expect.objectContaining({ langs: ["ts"], themes: ["pierre-dark", "pierre-light"], preferredHighlighter: "highlights" }),
  );
  // A language it can't load is plain text.
  expect(await screen.findByText("x", { selector: "code[data-lang]" })).toHaveAttribute("data-lang", "text");

  act(() => useUi.getState().setTheme("light"));
  expect(container.querySelector('code[data-lang="ts"]')).toHaveAttribute("data-theme", "pierre-light");
  act(() => useUi.getState().setTheme("dark"));
});
