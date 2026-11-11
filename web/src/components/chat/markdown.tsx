import { CheckIcon, CopyIcon, PlayIcon } from "lucide-react";
import { createContext, lazy, memo, Suspense, use, useState } from "react";
import ReactMarkdown, { type Components } from "react-markdown";
import remarkBreaks from "remark-breaks";
import remarkGfm from "remark-gfm";
import { cn } from "@/lib/utils";
import { MarkdownLink } from "./markdown-links";

/** Where a shell block's command runs, if anywhere. */
const RunContext = createContext<((command: string) => void) | undefined>(undefined);

/**
 * A block you can run in a terminal, as T3 Code decides: a finished shell
 * block of one line, not continued, with nothing invisible in it that would
 * make what runs differ from what shows. Its command, or null.
 */
export function runnableCommand(language: string | undefined, code: string): string | null {
  const command = code.trim();
  if (!/^(?:sh|bash|zsh|fish|shell|powershell|pwsh)$/.test(language ?? "")) return null;
  if (!code.endsWith("\n") || !command || command.endsWith("\\")) return null;
  return /[\p{Cc}\p{Cf}]/u.test(code.slice(0, -1)) ? null : command;
}

/** A fenced block, with its language and a copy button, and for a shell command "Run in terminal" (T3 Code's MarkdownCodeBlock). */
function CodeBlock({ language, code, raw }: { language?: string; code: string; raw: string }) {
  const [copied, setCopied] = useState(false);
  const run = use(RunContext);
  const command = run ? runnableCommand(language, raw) : null;
  return (
    <div className="group/code relative my-3 overflow-hidden rounded-lg border border-border/70 bg-secondary dark:bg-input/32">
      <div data-find-ignore className="flex h-8 items-center justify-between border-b border-border/60 px-3 text-2xs text-muted-foreground select-none">
        <span className="font-mono">{language ?? "text"}</span>
        <span className="flex items-center gap-1">
          {command && run && (
            <button
              type="button"
              aria-label="Run in terminal"
              title="Run in terminal"
              className="inline-flex items-center gap-1 rounded-sm px-1 opacity-0 transition-opacity group-hover/code:opacity-100 hover:text-foreground focus-visible:opacity-100"
              onClick={() => run(command)}
            >
              <PlayIcon className="size-3" />
              Run
            </button>
          )}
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
        </span>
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
    if (language || text.includes("\n")) return <CodeBlock language={language} code={text.replace(/\n$/, "")} raw={text} />;
    return (
      <code className="rounded-md border border-border/60 bg-secondary px-1 py-px font-mono text-[0.85em] dark:bg-input/32">
        {children}
      </code>
    );
  },
  a: ({ href, children }) => <MarkdownLink href={href}>{children}</MarkdownLink>,
  table: ({ children }) => (
    <div className="my-3 overflow-x-auto rounded-lg border">
      <table className="w-full border-collapse text-sm">{children}</table>
    </div>
  ),
  th: ({ children }) => <th className="border-b bg-secondary px-3 py-1.5 text-left font-medium">{children}</th>,
  td: ({ children }) => <td className="border-b border-border/60 px-3 py-1.5 align-top">{children}</td>,
};

const PLUGINS = [remarkGfm];
const BREAKING_PLUGINS = [remarkGfm, remarkBreaks];

/**
 * The agent's answers, as markdown (T3 Code's ChatMarkdown); `onRun` runs a
 * shell block's command, once it's finished. `lineBreaks`: a single newline
 * breaks the line, as in your messages.
 */
export const Markdown = memo(function Markdown({
  text,
  streaming,
  onRun,
  lineBreaks,
}: {
  text: string;
  streaming?: boolean;
  onRun?(command: string): void;
  lineBreaks?: boolean;
}) {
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
      <RunContext value={streaming ? undefined : onRun}>
        <ReactMarkdown remarkPlugins={lineBreaks ? BREAKING_PLUGINS : PLUGINS} components={components}>
          {text}
        </ReactMarkdown>
      </RunContext>
    </div>
  );
});
