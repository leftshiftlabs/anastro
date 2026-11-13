import { CheckIcon, CodeIcon, CopyIcon, NetworkIcon, PlayIcon, WrapTextIcon } from "lucide-react";
import { createContext, lazy, memo, type ReactNode, Suspense, use, useState } from "react";
import ReactMarkdown, { type Components } from "react-markdown";
import remarkBreaks from "remark-breaks";
import remarkGfm from "remark-gfm";
import remarkMath from "remark-math";
import { remarkDetails } from "@/lib/markdown-extras";
import { useUi } from "@/lib/store";
import { cn } from "@/lib/utils";
import { MarkdownDetails, MarkdownImage, MarkdownMath, MarkdownTable, MermaidDiagram } from "./markdown-extras";
import { MarkdownLink } from "./markdown-links";

/** Where a shell block's command runs, if anywhere. */
const RunContext = createContext<((command: string) => void) | undefined>(undefined);
/** The answer is still streaming: a diagram waits for the whole of it. */
const StreamingContext = createContext(false);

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

function HeaderButton({ label, onClick, pressed, children }: { label: string; onClick(): void; pressed?: boolean; children: ReactNode }) {
  return (
    <button
      type="button"
      aria-label={label}
      aria-pressed={pressed}
      title={label}
      className={cn(
        "inline-flex max-md:min-h-11 max-md:min-w-11 items-center justify-center gap-1 rounded-sm px-1 opacity-0 transition-opacity group-hover/code:opacity-100 hover:text-foreground focus-visible:opacity-100 max-md:opacity-100 pointer-coarse:opacity-100",
        pressed && "text-foreground",
      )}
      onClick={onClick}
    >
      {children}
    </button>
  );
}

/**
 * A fenced block (T3 Code's MarkdownCodeBlock): its language, a line wrap
 * toggle (wrapped to start with as Settings say), a copy button, and for a
 * shell command "Run in terminal"; a Mermaid block is drawn, its code a
 * click away.
 */
function CodeBlock({ language, code, raw }: { language?: string; code: string; raw: string }) {
  const [copied, setCopied] = useState(false);
  const [wrapped, setWrapped] = useState(() => useUi.getState().wordWrap);
  const [view, setView] = useState<"diagram" | "code">("diagram");
  const [drawFailed, setDrawFailed] = useState(false);
  const run = use(RunContext);
  const streaming = use(StreamingContext);
  const command = run ? runnableCommand(language, raw) : null;
  const diagram = language === "mermaid" && !streaming && !drawFailed;
  const showDiagram = diagram && view === "diagram";
  return (
    <div className="group/code relative my-3 overflow-hidden rounded-lg border border-border/70 bg-secondary dark:bg-input/32">
      <div data-find-ignore className="flex h-8 max-md:h-11 items-center justify-between border-b border-border/60 px-3 text-2xs text-muted-foreground select-none">
        <span className="font-mono">{language ?? "text"}</span>
        <span className="flex items-center gap-1" role="toolbar" aria-label="Code block actions">
          {diagram && (
            <HeaderButton label={showDiagram ? "Show code" : "Show diagram"} onClick={() => setView(showDiagram ? "code" : "diagram")}>
              {showDiagram ? <CodeIcon className="size-3" /> : <NetworkIcon className="size-3" />}
              {showDiagram ? "Code" : "Diagram"}
            </HeaderButton>
          )}
          {command && run && (
            <HeaderButton label="Run in terminal" onClick={() => run(command)}>
              <PlayIcon className="size-3" />
              Run
            </HeaderButton>
          )}
          {!showDiagram && (
            <HeaderButton label={wrapped ? "Disable line wrap" : "Wrap lines"} pressed={wrapped} onClick={() => setWrapped(!wrapped)}>
              <WrapTextIcon className="size-3" />
            </HeaderButton>
          )}
          <HeaderButton
            label="Copy code"
            onClick={() => {
              void navigator.clipboard?.writeText(code);
              setCopied(true);
              setTimeout(() => setCopied(false), 1500);
            }}
          >
            {copied ? <CheckIcon className="size-3" /> : <CopyIcon className="size-3" />}
            {copied ? "Copied" : "Copy"}
          </HeaderButton>
        </span>
      </div>
      {showDiagram ? (
        <MermaidDiagram code={code} onFailed={() => setDrawFailed(true)} />
      ) : (
        <Suspense
          fallback={
            // Its size until the highlighted code replaces it, as T3 Code holds the place.
            <pre
              aria-hidden
              className={cn("invisible overflow-x-auto p-3 font-mono text-(length:--font-size-code) leading-relaxed", wrapped && "whitespace-pre-wrap break-words")}
            >
              <code>{code}</code>
            </pre>
          }
        >
          <HighlightedCode code={code} language={highlightLanguage(language)} wrap={wrapped} />
        </Suspense>
      )}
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
    // remark-math's, when math is on.
    const math = /\bmath-(inline|display)\b/.exec(className ?? "")?.[1];
    if (math) return <MarkdownMath tex={text} display={math === "display"} />;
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
  table: ({ children }) => <MarkdownTable>{children}</MarkdownTable>,
  img: ({ src, alt }) => <MarkdownImage src={typeof src === "string" ? src : undefined} alt={alt} />,
  details: ({ children, open }) => <MarkdownDetails open={open}>{children}</MarkdownDetails>,
  th: ({ children }) => <th className="border-b bg-secondary px-3 py-1.5 text-left font-medium">{children}</th>,
  td: ({ children }) => <td className="border-b border-border/60 px-3 py-1.5 align-top">{children}</td>,
};

const MATH = [remarkMath, { singleDollarTextMath: true }] as const;
/** By whether a single newline breaks the line, and whether math typesets. */
const PLUGINS = {
  plain: [remarkGfm, remarkDetails],
  breaks: [remarkGfm, remarkDetails, remarkBreaks],
  math: [MATH, remarkGfm, remarkDetails],
  mathBreaks: [MATH, remarkGfm, remarkDetails, remarkBreaks],
};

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
  const math = useUi((s) => s.math);
  const plugins = PLUGINS[math ? (lineBreaks ? "mathBreaks" : "math") : lineBreaks ? "breaks" : "plain"];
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
        <StreamingContext value={!!streaming}>
          <ReactMarkdown remarkPlugins={plugins as never} components={components}>
            {text}
          </ReactMarkdown>
        </StreamingContext>
      </RunContext>
    </div>
  );
});
