// T3 Code's link chips (MIT; see THIRD_PARTY_NOTICES.md): components/ContextChip.tsx,
// chat/MarkdownThreadLink.tsx and chat/MarkdownFileLink.tsx. A link in a message
// or an answer to a thread here opens it in place; one to a file opens it in the
// Files tab, at the line it cites.
import { useRouter } from "@tanstack/react-router";
import { cva } from "class-variance-authority";
import { QueryClientContext } from "@tanstack/react-query";
import { CopyIcon, FileIcon, MessagesSquareIcon, ServerIcon } from "lucide-react";
import { type ReactNode, use, useRef, useState } from "react";
import { machinesQuery } from "@/api/queries";
import { fileLinkTarget } from "@/lib/chat-context";
import { machineOfLink, threadOfUrl } from "@/lib/composer-menu";
import { useUi } from "@/lib/store";
import { cn } from "@/lib/utils";
import { notify } from "../notices";
import { FileEntryIcon } from "../pierre";
import { Menu, MenuItem, MenuPopup } from "../ui/menu";
import { showCopiedNotice } from "../ui/toast";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";

export const chip = cva(
  "inline-flex h-[1.41em] max-w-full items-center gap-[0.33em] rounded-[0.5em] border px-[0.5em] align-middle font-medium text-[0.86em] leading-none whitespace-nowrap [&_svg]:block [&_svg]:size-[1.17em] [&_svg]:shrink-0 [button&]:cursor-pointer [button&]:transition-colors focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-foreground [--context-chip-border:color-mix(in_oklab,var(--context-chip-accent)_34%,var(--contrast-border))] [--context-chip-foreground:color-mix(in_oklab,var(--context-chip-accent)_22%,var(--contrast-foreground))] border-(--context-chip-border) bg-(--context-chip-accent)/11 text-(--context-chip-foreground) [button&]:hover:bg-(--context-chip-accent)/17",
  {
    variants: {
      kind: {
        mention: "[--context-chip-accent:oklch(0.62_0.11_215)]",
        thread: "[--context-chip-accent:oklch(0.62_0.12_60)]",
        terminal: "[--context-chip-accent:oklch(0.62_0.134_163)]",
        "review-comment": "[--context-chip-accent:oklch(0.62_0.16_292)]",
        citation: "[--context-chip-accent:oklch(0.62_0.16_259)]",
        machine: "[--context-chip-accent:oklch(0.62_0.09_320)]",
      },
    },
  },
);

const basename = (path: string) => path.slice(path.lastIndexOf("/") + 1);

/** A file mentioned, as a chip naming it; it opens the file on the machine shown, if any, at `line`. */
export function MentionChip({ label, path, line, after }: { label: string; path: string; line?: number; after?: ReactNode }) {
  const machine = useUi((s) => s.inspector.machine);
  const open = () => machine && useUi.getState().inspectFile(machine, path, line);
  const body = (
    <>
      <FileEntryIcon path={path} className="size-[1.17em]" />
      <span className="block min-w-0 truncate leading-tight">{label}</span>
    </>
  );
  return (
    <Tooltip>
      {after ? (
        <span className={chip({ kind: "mention" })}>
          <TooltipTrigger
            render={<button type="button" className="inline-flex min-w-0 cursor-pointer items-center gap-[0.33em]" aria-label={`File ${path}`} onClick={open} />}
          >
            {body}
          </TooltipTrigger>
          {after}
        </span>
      ) : (
        <TooltipTrigger render={<button type="button" className={chip({ kind: "mention" })} aria-label={`File ${path}`} onClick={open} />}>
          {body}
        </TooltipTrigger>
      )}
      <TooltipPopup side="top">{line ? `${path}:${line}` : path}</TooltipPopup>
    </Tooltip>
  );
}

/** A thread mentioned, as a chip naming it that opens it here, not in a new tab. */
export function ThreadChip({ label, project, thread, after }: { label: string; project: string; thread: string; after?: ReactNode }) {
  const router = useRouter({ warn: false });
  return (
    <span className={chip({ kind: "thread" })}>
      <button
        type="button"
        className="inline-flex min-w-0 cursor-pointer items-center gap-[0.33em]"
        aria-label={`Thread ${label}`}
        onClick={() => void router?.navigate({ to: "/projects/$projectId/threads/$threadId", params: { projectId: project, threadId: thread } })}
      >
        <MessagesSquareIcon aria-hidden="true" />
        <span className="block min-w-0 truncate leading-tight">{label}</span>
      </button>
      {after}
    </span>
  );
}

/**
 * A machine mentioned (T3 Code's EnvironmentContextChip): its name, opening
 * it in the panel when it's one of the thread's.
 */
export function MachineMentionChip({ label, machine, after }: { label: string; machine: string; after?: ReactNode }) {
  const client = use(QueryClientContext);
  const thread = useUi((s) => s.thread);
  const known = () => (thread ? client?.getQueryData(machinesQuery({ thread }).queryKey) : undefined)?.find((m) => m.name === machine || m.id === machine);
  return (
    <span className={chip({ kind: "machine" })}>
      <Tooltip>
        <TooltipTrigger
          render={
            <button
              type="button"
              className="inline-flex min-w-0 cursor-pointer items-center gap-[0.33em]"
              aria-label={`Machine, ${label}`}
              onClick={() => {
                const m = known();
                if (m) useUi.getState().inspect("machine", m.id);
              }}
            />
          }
        >
          <ServerIcon aria-hidden="true" />
          <span className="block min-w-0 truncate leading-tight">{label}</span>
        </TooltipTrigger>
        <TooltipPopup side="top">Machine {machine}</TooltipPopup>
      </Tooltip>
      {after}
    </span>
  );
}

function copy(text: string, what: string) {
  void (navigator.clipboard?.writeText(text) ?? Promise.reject(new Error("The clipboard isn't available.")))
    .then(() => showCopiedNotice(`${what} copied`, text))
    .catch((e: Error) => notify(`Copying the ${what.toLowerCase()}: ${e.message}`));
}

/**
 * A file an answer cites, as a chip (T3 Code's MarkdownFileLink): a click opens
 * it in the Files tab at the cited line, on the machine shown; its menu (a
 * right click) copies the path.
 */
export function FileLinkChip({ label, path, line }: { label: string; path: string; line?: number }) {
  const machine = useUi((s) => s.inspector.machine);
  const [menu, setMenu] = useState(false);
  const anchor = useRef<HTMLButtonElement>(null);
  const cited = line ? `${path}:${line}` : path;
  return (
    <>
      <Tooltip>
        <TooltipTrigger
          render={
            <button
              ref={anchor}
              type="button"
              className={cn(chip({ kind: "mention" }), "mx-px")}
              aria-label={`Open ${cited}`}
              aria-haspopup="menu"
              onClick={() => (machine ? useUi.getState().inspectFile(machine, path, line) : setMenu(true))}
              onContextMenu={(e) => {
                e.preventDefault();
                setMenu(true);
              }}
            />
          }
        >
          {basename(path) ? <FileEntryIcon path={path} className="size-[1.17em]" /> : <FileIcon aria-hidden="true" />}
          <span className="block min-w-0 truncate leading-tight">{label}</span>
        </TooltipTrigger>
        <TooltipPopup side="top">{machine ? cited : `${cited} (no machine shown to open it on)`}</TooltipPopup>
      </Tooltip>
      <Menu open={menu} onOpenChange={setMenu}>
        <MenuPopup anchor={anchor} align="start">
          {machine && (
            <MenuItem onClick={() => useUi.getState().inspectFile(machine, path, line)}>
              <FileIcon /> Open in Files
            </MenuItem>
          )}
          <MenuItem onClick={() => copy(path, "Path")}>
            <CopyIcon /> Copy path
          </MenuItem>
          {line !== undefined && (
            <MenuItem onClick={() => copy(cited, "Path and line")}>
              <CopyIcon /> Copy path and line
            </MenuItem>
          )}
        </MenuPopup>
      </Menu>
    </>
  );
}

function textOf(node: ReactNode): string {
  if (typeof node === "string" || typeof node === "number") return String(node);
  if (Array.isArray(node)) return node.map(textOf).join("");
  if (node && typeof node === "object" && "props" in node) return textOf((node.props as { children?: ReactNode }).children);
  return "";
}

/** The thread a link opens here: one to a thread's page, or its path (as `splitMentions` reads them). */
export function inAppThread(href: string): { project: string; thread: string } | null {
  return threadOfUrl(href.startsWith("/") && !href.startsWith("//") ? `http://here${href}` : href);
}

/** A link in markdown: a thread here as its chip, a file as its chip, anything else in a new tab. */
export function MarkdownLink({ href, children }: { href?: string; children?: ReactNode }) {
  const label = textOf(children);
  const machine = href ? machineOfLink(href) : null;
  if (machine) return <MachineMentionChip label={label || machine} machine={machine} />;
  const thread = href ? inAppThread(href) : null;
  if (thread) return <ThreadChip label={label || "Thread"} project={thread.project} thread={thread.thread} />;
  const file = href ? fileLinkTarget(href) : null;
  if (file) {
    // A link written as its own path reads as the file's name and line.
    const shown = !label || label === href || label === file.path ? `${basename(file.path) || file.path}${file.line ? `:${file.line}` : ""}` : label;
    return <FileLinkChip label={shown} path={file.path} line={file.line} />;
  }
  return (
    <a href={href} target="_blank" rel="noreferrer" className="text-primary underline-offset-4 hover:underline">
      {children}
    </a>
  );
}

