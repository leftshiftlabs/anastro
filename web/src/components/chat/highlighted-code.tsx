// T3 Code's code highlighting in chat (MIT; see THIRD_PARTY_NOTICES.md):
// lib/syntaxHighlighting.ts and ChatMarkdown.tsx's ShikiCodeBlock. Loaded
// lazily by the markdown, on Pierre's shared highlighter.
import { type DiffsHighlighter, getSharedHighlighter } from "@pierre/diffs";
import { use, useMemo } from "react";
import { DIFF_THEMES } from "@/lib/diff-rendering";
import { useUi } from "@/lib/store";
import { PREFERRED_HIGHLIGHTER } from "../pierre";

const highlighters = new Map<string, Promise<DiffsHighlighter | null>>();

/**
 * The shared highlighter with a language loaded (and both themes, so a
 * theme switch needs nothing new); with `text` for a language it can't
 * load, null if even that fails. The diffs share it, so it takes their type.
 */
function highlighterFor(language: string): Promise<DiffsHighlighter | null> {
  let found = highlighters.get(language);
  if (!found) {
    found = getSharedHighlighter({
      themes: [DIFF_THEMES.dark, DIFF_THEMES.light],
      langs: [language],
      preferredHighlighter: PREFERRED_HIGHLIGHTER,
    }).catch(() => (language === "text" ? null : highlighterFor("text")));
    highlighters.set(language, found);
  }
  return found;
}

export default function HighlightedCode({ code, language }: { code: string; language: string }) {
  const theme = DIFF_THEMES[useUi((s) => s.theme)];
  const highlighter = use(highlighterFor(language));
  const html = useMemo(() => {
    if (!highlighter) return null;
    try {
      return highlighter.codeToHtml(code, { lang: language, theme });
    } catch {
      return highlighter.codeToHtml(code, { lang: "text", theme });
    }
  }, [highlighter, code, language, theme]);
  if (html === null) {
    return (
      <pre className="overflow-x-auto p-3 font-mono text-(length:--font-size-code) leading-relaxed text-foreground/90">
        <code>{code}</code>
      </pre>
    );
  }
  return (
    <div
      className="chat-markdown-shiki [&_pre]:overflow-x-auto [&_pre]:bg-transparent! [&_pre]:p-3 [&_pre]:font-mono [&_pre]:text-(length:--font-size-code) [&_pre]:leading-relaxed"
      dangerouslySetInnerHTML={{ __html: html }}
    />
  );
}
