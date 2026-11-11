// T3 Code's code highlighting in chat (MIT; see THIRD_PARTY_NOTICES.md):
// lib/syntaxHighlighting.ts and ChatMarkdown.tsx's ShikiCodeBlock. Loaded
// lazily by the markdown, on Pierre's shared highlighter.
import { type DiffsHighlighter, getSharedHighlighter } from "@pierre/diffs";
import { use, useEffect, useMemo, useState } from "react";
import { DIFF_THEMES } from "@/lib/diff-rendering";
import { useUi } from "@/lib/store";
import { cn } from "@/lib/utils";
import { PREFERRED_HIGHLIGHTER } from "../pierre";

const highlighters = new Map<string, Promise<DiffsHighlighter | null>>();
const loaded = new Map<string, DiffsHighlighter | null>();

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

/**
 * `code` as coloured spans for a `<pre>` of its own (T3 Code's SyntaxTokens):
 * a tool call's JSON, its shell command, a diff. Plain text when the
 * language won't load.
 */
export function HighlightedTokens({ code, language }: { code: string; language: string }) {
  const theme = DIFF_THEMES[useUi((s) => s.theme)];
  // Without suspending: a row that opens shows its text at once, coloured a moment later.
  const [highlighter, setHighlighter] = useState(() => loaded.get(language));
  useEffect(() => {
    let live = true;
    void highlighterFor(language).then((h) => {
      loaded.set(language, h);
      if (live) setHighlighter(h);
    });
    return () => {
      live = false;
    };
  }, [language]);
  const tokens = useMemo(() => {
    try {
      return highlighter?.codeToTokens(code, { lang: language, theme }).tokens ?? null;
    } catch {
      return null;
    }
  }, [highlighter, code, language, theme]);
  if (!tokens) return code;
  return tokens.flatMap((line, i) => [
    i > 0 ? "\n" : "",
    ...line.map((t, j) => (
      <span key={`${i}:${j}`} style={{ color: t.color }}>
        {t.content}
      </span>
    )),
  ]);
}

/** `wrap`: long lines wrap rather than scroll. */
export default function HighlightedCode({ code, language, wrap }: { code: string; language: string; wrap?: boolean }) {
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
      <pre className={cn("overflow-x-auto p-3 font-mono text-(length:--font-size-code) leading-relaxed text-foreground/90", wrap && "whitespace-pre-wrap break-words")}>
        <code>{code}</code>
      </pre>
    );
  }
  return (
    <div
      data-wrapped={wrap ? "" : undefined}
      className={cn(
        "chat-markdown-shiki [&_pre]:overflow-x-auto [&_pre]:bg-transparent! [&_pre]:p-3 [&_pre]:font-mono [&_pre]:text-(length:--font-size-code) [&_pre]:leading-relaxed",
        wrap && "[&_pre]:whitespace-pre-wrap [&_pre]:break-words",
      )}
      dangerouslySetInnerHTML={{ __html: html }}
    />
  );
}
