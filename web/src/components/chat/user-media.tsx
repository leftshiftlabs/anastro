// T3 Code's user message media (MIT; see THIRD_PARTY_NOTICES.md):
// chat/TimelineUserMessageRow.tsx's media block, UserFileCard and file rows.
// Images sit above the bubble as their own shape, several as one collage;
// files open a preview.
import { DownloadIcon, EyeIcon } from "lucide-react";
import { fence, fenceLanguage } from "@/lib/chat-context";
import type { AttachedFile } from "@/lib/entries";
import { fileSize } from "@/lib/format";
import { cn } from "@/lib/utils";
import { FileEntryIcon } from "../pierre";
import { Button } from "../ui/button";
import { Dialog, DialogHeader, DialogPanel, DialogPopup, DialogTitle } from "../ui/dialog";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";
import { Markdown } from "./markdown";

const MEDIA_EDGE =
  "relative after:pointer-events-none after:absolute after:inset-0 after:z-10 after:rounded-[inherit] after:ring-1 after:ring-inset after:ring-black/9 dark:after:ring-white/12";

export type Image = { src: string; name: string };

/**
 * A message's images, on their own above its bubble: one keeps its shape,
 * several share one rounded collage split by hairlines. `corners`: where it
 * touches the bubble or a neighbouring message, it tightens like the bubble.
 */
export function MediaBlock({ images, corners, onOpen }: { images: Image[]; corners?: string; onOpen(index: number): void }) {
  const n = images.length;
  const lone = n === 1;
  return (
    <div
      className={cn(
        "grid",
        lone
          ? "max-w-full"
          : cn(
              MEDIA_EDGE,
              "w-80 max-w-full gap-px overflow-hidden rounded-2xl bg-black/9 dark:bg-white/12",
              corners,
              n === 2 ? "auto-rows-[12rem] grid-cols-2" : n === 3 ? "auto-rows-[calc(6rem-0.5px)] grid-cols-[3fr_2fr]" : "auto-rows-[6rem] grid-cols-2",
            ),
      )}
    >
      {images.map((image, i) => (
        <div
          key={i}
          className={cn(
            lone
              ? cn(MEDIA_EDGE, "overflow-hidden rounded-2xl bg-background/70", corners)
              : cn("overflow-hidden bg-background", n === 3 && i === 0 && "row-span-2", n > 3 && n % 2 === 1 && i === n - 1 && "col-span-2"),
          )}
        >
          <button type="button" className="block h-full w-full cursor-zoom-in" aria-label={`Preview ${image.name}`} onClick={() => onOpen(i)}>
            <img
              src={image.src}
              alt={image.name}
              decoding="async"
              loading="lazy"
              className={cn("block transform-gpu", lone ? "h-48 w-auto min-w-24 max-w-full object-cover" : "size-full object-cover")}
            />
          </button>
        </div>
      ))}
    </div>
  );
}

const sizeOf = (file: AttachedFile) => fileSize(new TextEncoder().encode(file.text).byteLength);

function DownloadButton({ file, onDownload }: { file: AttachedFile; onDownload(file: AttachedFile): void }) {
  return (
    <Tooltip>
      <TooltipTrigger render={<Button size="icon-xs" variant="ghost-muted" aria-label={`Download ${file.name}`} onClick={() => onDownload(file)} />}>
        <DownloadIcon />
      </TooltipTrigger>
      <TooltipPopup side="top">Download {file.name}</TooltipPopup>
    </Tooltip>
  );
}

/** A file sent without words: a card of its own, its kind and size, that opens a preview. */
export function FileCard({ file, onPreview, onDownload }: { file: AttachedFile; onPreview(): void; onDownload(file: AttachedFile): void }) {
  const extension = /\.([a-z0-9]{1,8})$/i.exec(file.name)?.[1]?.toUpperCase() ?? "File";
  return (
    <div className="flex w-64 max-w-full items-center gap-1 rounded-2xl bg-message py-2 ps-2 pe-1 text-message-foreground">
      <button
        type="button"
        aria-label={`Preview ${file.name}`}
        onClick={onPreview}
        className="group/file flex min-w-0 flex-1 cursor-pointer items-center gap-3 rounded-xl text-left focus-visible:ring-2 focus-visible:ring-ring/70 focus-visible:outline-none focus-visible:ring-inset"
      >
        <span className="flex size-9 shrink-0 items-center justify-center rounded-lg bg-background/60">
          <FileEntryIcon path={file.name} />
        </span>
        <span className="min-w-0 flex-1">
          <span className="block truncate text-sm font-medium group-hover/file:underline">{file.name}</span>
          <span className="block text-xs text-muted-foreground tabular-nums">
            {extension} · {sizeOf(file)}
          </span>
        </span>
      </button>
      <DownloadButton file={file} onDownload={onDownload} />
    </div>
  );
}

/** A file in a bubble with words: its name, which opens a preview, and a download. */
export function FileRow({ file, onPreview, onDownload }: { file: AttachedFile; onPreview(): void; onDownload(file: AttachedFile): void }) {
  return (
    <div className="flex min-w-0 items-center gap-1">
      <button
        type="button"
        aria-label={`Preview ${file.name}`}
        onClick={onPreview}
        className="flex min-w-0 flex-1 cursor-pointer items-center gap-2 rounded-md py-1 text-left text-sm hover:underline focus-visible:ring-2 focus-visible:ring-ring/70 focus-visible:outline-none focus-visible:ring-inset"
      >
        <FileEntryIcon path={file.name} />
        <span className="min-w-0 flex-1 truncate">{file.name}</span>
        <EyeIcon className="size-4 shrink-0" />
      </button>
      <DownloadButton file={file} onDownload={onDownload} />
    </div>
  );
}

/** A file you sent, its text highlighted, to read without downloading it. */
export function FilePreview({ file, onClose }: { file: AttachedFile; onClose(): void }) {
  return (
    <Dialog open onOpenChange={(open) => !open && onClose()}>
      <DialogPopup className="max-w-3xl">
        <DialogHeader>
          <DialogTitle className="truncate pe-8 font-mono text-sm">{file.name}</DialogTitle>
          <p className="text-xs text-muted-foreground tabular-nums">{sizeOf(file)}</p>
        </DialogHeader>
        <DialogPanel>
          <Markdown text={fence(file.text.replace(/\n$/, ""), fenceLanguage(file.name))} />
        </DialogPanel>
      </DialogPopup>
    </Dialog>
  );
}
