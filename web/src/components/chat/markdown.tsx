import { CheckIcon, CopyIcon } from "lucide-react";
import { lazy, memo, Suspense, useState } from "react";
import ReactMarkdown, { type Components } from "react-markdown";
import remarkGfm from "remark-gfm";
import { cn } from "@/lib/utils";

/** A fenced block, with its language and a copy button (T3 Code's MarkdownCodeBlock). */
function CodeBlock({ language, code }: { language?: string; code: string }) {
  const [copied, setCopied] = useState(false);
  return (
    <div className="group/code relative my-3 overflow-hidden rounded-lg border border-border/70 bg-secondary dark:bg-input/32">
      <div data-find-ignore className="flex h-8 items-center justify-between border-b border-border/60 px-3 text-2xs text-muted-foreground">
        <span className="font-mono">{language ?? "text"}</span>
        <button
          type="button"
          aria-label="Copy code"
          className="inline-flex items-center gap-1 rounded-sm px-1 opacity-0 transition-opacity group-hover/code:opacity-100 hover:text-foreground focus-visible:opacity-100"
          onClick={() => {
            void navigator.clipboard?.writeText(code);
            setCopied(true);
            setTimeout(() => setCopied(false), 1500);
          }}
        >
          {copied ? <CheckIcon className="size-3" /> : <CopyIcon className="size-3" />}
          {copied ? "Copied" : "Copy"}
        </button>
      </div>
      <Suspense
        fallback={
          // Its size until the highlighted code replaces it, as T3 Code holds the place.
          <pre aria-hidden className="invisible overflow-x-auto p-3 font-mono text-(length:--font-size-code) leading-relaxed">
            <code>{code}</code>
          </pre>
        }
      >
        <HighlightedCode code={code} language={highlightLanguage(language)} />
      </Suspense>
    </div>
  );
}

const HighlightedCode = lazy(() => import("./highlighted-code"));

/** A fence's language as the highlighter knows it: `text` without one; no grammar for gitignore, ini is close (T3 Code's). */
function highlightLanguage(language: string | undefined): string {
  if (!language) return "text";
  return language === "gitignore" ? "ini" : language;
}

const components: Components = {
  pre: ({ children }) => <>{children}</>,
  code: ({ className, children }) => {
    const text = String(children ?? "");
    const language = /language-([\w-]+)/.exec(className ?? "")?.[1];
    // Fenced blocks end in a newline, or name a language; anything else is inline.
    if (language || text.includes("\n")) return <CodeBlock language={language} code={text.replace(/\n$/, "")} />;
    return (
      <code className="rounded-md border border-border/60 bg-secondary px-1 py-px font-mono text-[0.85em] dark:bg-input/32">
        {children}
      </code>
    );
  },
  a: ({ href, children }) => (
    <a href={href} target="_blank" rel="noreferrer" className="text-primary underline-offset-4 hover:underline">
      {children}
    </a>
  ),
  table: ({ children }) => (
    <div className="my-3 overflow-x-auto rounded-lg border">
      <table className="w-full border-collapse text-sm">{children}</table>
    </div>
  ),
  th: ({ children }) => <th className="border-b bg-secondary px-3 py-1.5 text-left font-medium">{children}</th>,
  td: ({ children }) => <td className="border-b border-border/60 px-3 py-1.5 align-top">{children}</td>,
};

/** The agent's answers, as markdown (T3 Code's ChatMarkdown, without its extras). */
export const Markdown = memo(function Markdown({ text, streaming }: { text: string; streaming?: boolean }) {
  return (
    <div
      className={cn(
        "chat-markdown min-w-0 text-[0.9375rem] leading-relaxed text-foreground wrap-break-word",
        "[&_p]:my-2 [&_p:first-child]:mt-0 [&_p:last-child]:mb-0",
        "[&_ul]:my-2 [&_ul]:list-disc [&_ul]:ps-6 [&_ol]:my-2 [&_ol]:list-decimal [&_ol]:ps-6 [&_li]:my-0.5",
        "[&_h1]:mt-5 [&_h1]:mb-2 [&_h1]:text-xl [&_h1]:font-semibold [&_h2]:mt-5 [&_h2]:mb-2 [&_h2]:text-lg [&_h2]:font-semibold",
        "[&_h3]:mt-4 [&_h3]:mb-1.5 [&_h3]:font-semibold [&_blockquote]:border-l-2 [&_blockquote]:ps-3 [&_blockquote]:text-muted-foreground",
        "[&_hr]:my-4 [&_strong]:font-semibold",
        streaming && "[&>*:last-child]:after:ms-0.5 [&>*:last-child]:after:animate-pulse [&>*:last-child]:after:content-['▍']",
      )}
    >
      <ReactMarkdown remarkPlugins={[remarkGfm]} components={components}>
        {text}
      </ReactMarkdown>
    </div>
  );
});
