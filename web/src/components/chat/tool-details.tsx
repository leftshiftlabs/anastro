// T3 Code's tool call inspector (MIT; see THIRD_PARTY_NOTICES.md):
// chat/V2ItemInspector.tsx and ShellCommandBlock.tsx. An open call shows its
// command highlighted, its arguments (JSON highlighted), its output, the
// images it returned, and for a committing command the files it changed.
import { useQuery } from "@tanstack/react-query";
import { FileDiffIcon } from "lucide-react";
import { type ReactNode, useEffect, useState } from "react";
import { machineDiffQuery } from "@/api/queries";
import type { TurnChange } from "@/lib/diff-scopes";
import type { ToolCall } from "@/lib/entries";
import { changedFiles, hasNonZeroStat, summarizeTurnDiffStats } from "@/lib/turn-diff-tree";
import { cn } from "@/lib/utils";
import { DiffStatLabel } from "../diff-panel";
import { Button } from "../ui/button";
import { ExpandedImageDialog, type ExpandedImages } from "./expanded-image-dialog";

type Tokens = typeof import("./highlighted-code").HighlightedTokens;
let tokens: Promise<Tokens> | undefined;
let Loaded: Tokens | undefined;

const MONO = "font-mono text-(length:--font-size-code) leading-relaxed whitespace-pre-wrap break-words select-text";

/** `code` coloured once the highlighter loads, plain until then; its chunk loads with the first call opened. */
function Highlighted({ code, language }: { code: string; language: string }) {
  const [Tokens, setTokens] = useState(() => Loaded);
  useEffect(() => {
    if (Tokens) return;
    let live = true;
    void (tokens ??= import("./highlighted-code").then((m) => (Loaded = m.HighlightedTokens))).then((t) => live && setTokens(() => t));
    return () => {
      live = false;
    };
  }, [Tokens]);
  return Tokens ? <Tokens code={code} language={language} /> : code;
}

/** Text that is JSON (a value, or several separated by blank lines or one a line), pretty-printed; else null (T3 Code's isJsonToolText). */
export function jsonText(text: string): string | null {
  const trimmed = text.trim();
  if (!/^[[{]/.test(trimmed)) return null;
  const parse = (t: string) => {
    try {
      return { value: JSON.parse(t) as unknown };
    } catch {
      return undefined;
    }
  };
  const whole = parse(trimmed);
  if (whole) return JSON.stringify(whole.value, null, 2);
  const docs = trimmed.split(/\n\s*\n|\n(?=[[{])/).map((d) => parse(d.trim()));
  return docs.length > 1 && docs.every((d) => d) ? docs.map((d) => JSON.stringify(d!.value, null, 2)).join("\n\n") : null;
}

const URL_PATTERN = /https?:\/\/[^\s<>"'`)\]]+/g;

/** Plain output with its links clickable, as a search's results read. */
function Linked({ text }: { text: string }) {
  const out: ReactNode[] = [];
  let at = 0;
  for (const m of text.matchAll(URL_PATTERN)) {
    const url = m[0].replace(/[.,;:!?]+$/, "");
    out.push(text.slice(at, m.index));
    out.push(
      <a key={m.index} href={url} target="_blank" rel="noreferrer" className="text-primary underline-offset-4 hover:underline">
        {url}
      </a>,
    );
    at = m.index + url.length;
  }
  out.push(text.slice(at));
  return out;
}

/** A value from a call's arguments or output: JSON highlighted, a diff as one, else text with its links. */
function Value({ text, language, className }: { text: string; language?: string; className?: string }) {
  const json = language ? null : jsonText(text);
  return (
    <pre className={cn("max-h-80 overflow-auto", MONO, className)}>
      {json !== null ? <Highlighted code={json} language="json" /> : language ? <Highlighted code={text} language={language} /> : <Linked text={text} />}
    </pre>
  );
}

/** A call's arguments, a line each, `key value` (T3 Code's toolCallLines): strings as written, the rest as JSON. */
function Args({ args }: { args: Record<string, unknown> }) {
  const lines = Object.entries(args).filter(([, v]) => v !== undefined);
  if (lines.length === 0) return null;
  return (
    <div className={cn("text-foreground/85", MONO)}>
      {lines.map(([key, value]) => {
        const text = typeof value === "string" && value !== "" ? value : (JSON.stringify(value, null, 2) ?? String(value));
        const json = typeof value === "string" ? jsonText(value) : text;
        return (
          <div key={key}>
            <span className="text-muted-foreground">{key} </span>
            {json !== null ? <Highlighted code={json} language="json" /> : text}
          </div>
        );
      })}
    </div>
  );
}

/** The files a committing command changed, each with its lines added and removed, and the way to its diff. */
function CallChanges({ change, onOpen }: { change: TurnChange; onOpen(path?: string): void }) {
  const diff = useQuery(machineDiffQuery(change.machine, change.from, change.to));
  const files = diff.data ? changedFiles(diff.data) : [];
  if (files.length === 0) return null;
  const stat = summarizeTurnDiffStats(files);
  return (
    <div className="space-y-1 text-xs">
      <div className="flex flex-wrap items-center gap-2">
        <span className="text-muted-foreground">
          {files.length} changed file{files.length === 1 ? "" : "s"}
        </span>
        {hasNonZeroStat(stat) && <DiffStatLabel additions={stat.additions} deletions={stat.deletions} layout="inline" className="text-xs" />}
        <Button size="xs" variant="outline" onClick={() => onOpen(files[0]?.path)}>
          <FileDiffIcon /> Open diff
        </Button>
      </div>
      <ul className="space-y-0.5 font-mono text-muted-foreground">
        {files.map((f) => (
          <li key={f.path} className="flex min-w-0 items-center gap-2">
            <button type="button" className="min-w-0 cursor-pointer truncate text-left hover:text-foreground hover:underline" onClick={() => onOpen(f.path)}>
              {f.path}
            </button>
            {f.stat && hasNonZeroStat(f.stat) && <DiffStatLabel additions={f.stat.additions} deletions={f.stat.deletions} layout="inline" className="text-2xs" />}
          </li>
        ))}
      </ul>
    </div>
  );
}

/** What an open tool call shows (T3 Code's ToolCallBody). `change`: what a committing command changed, to list and open. */
export function ToolDetails({
  call,
  running,
  change,
  onOpenChange,
}: {
  call: ToolCall;
  running: boolean;
  change?: TurnChange;
  onOpenChange?(change: TurnChange, path?: string): void;
}) {
  const [expanded, setExpanded] = useState<ExpandedImages | null>(null);
  const command = typeof call.args.command === "string" ? call.args.command : undefined;
  // A command's machine shows on its row already.
  const args = Object.fromEntries(Object.entries(call.args).filter(([k]) => !(command && (k === "command" || k === "machine"))));
  const output = call.result?.text ?? call.live?.output;
  const images = (call.result?.images ?? []).map((src, i) => ({ src, name: `Output image ${i + 1}` }));
  return (
    <>
      {command && (
        <pre className={cn("text-foreground/85", MONO)}>
          <span className="text-muted-foreground select-none">$ </span>
          <Highlighted code={command.trim()} language="bash" />
        </pre>
      )}
      <Args args={args} />
      {images.length > 0 && (
        <div className="flex flex-wrap gap-2">
          {images.map((image, i) => (
            <button
              key={i}
              type="button"
              aria-label={`Preview ${image.name}`}
              className="cursor-zoom-in overflow-hidden rounded-lg border border-border/70"
              onClick={() => setExpanded({ images, index: i })}
            >
              <img src={image.src} alt={image.name} className="block max-h-64 max-w-full object-contain" />
            </button>
          ))}
        </div>
      )}
      {output ? (
        <Value text={output} language={call.name === "fs_diff" ? "diff" : undefined} className="text-muted-foreground" />
      ) : (
        !running && images.length === 0 && <p className="text-muted-foreground italic">No output.</p>
      )}
      {change && onOpenChange && <CallChanges change={change} onOpen={(path) => onOpenChange(change, path)} />}
      {expanded && <ExpandedImageDialog preview={expanded} onClose={() => setExpanded(null)} />}
    </>
  );
}
