// T3 Code's ComposerAttachmentStrip (MIT; see THIRD_PARTY_NOTICES.md): a
// draft's attachments over its text, each opening a preview, the ones past
// the first few behind "+N more".
import { FileIcon, XIcon } from "lucide-react";
import { useState } from "react";
import type { DraftFile } from "@/lib/drafts";
import { ExpandedImageDialog, type ExpandedImages } from "./expanded-image-dialog";
import { FilePreview } from "./user-media";

/** How many attachments show before "+N more". */
export const VISIBLE_ATTACHMENTS = 6;

const isImage = (f: { media_type: string }) => f.media_type.startsWith("image/");
const isText = (f: DraftFile) => /^text\/|json|xml|yaml|toml|javascript|typescript/.test(f.media_type);

function text(data: string): string {
  try {
    return new TextDecoder().decode(Uint8Array.from(atob(data), (c) => c.charCodeAt(0)));
  } catch {
    return "";
  }
}

function Remove({ name, onClick }: { name: string; onClick(): void }) {
  return (
    <button
      type="button"
      aria-label={`Remove ${name}`}
      onClick={onClick}
      className="absolute -top-1.5 -right-1.5 max-md:static max-md:size-11 max-md:shrink-0 max-md:opacity-100 flex size-5 items-center justify-center rounded-full border bg-popover text-muted-foreground opacity-0 shadow-sm transition-opacity group-hover/file:opacity-100 hover:text-foreground focus-visible:opacity-100"
    >
      <XIcon className="size-3" />
    </button>
  );
}

const TILE = "flex h-14 max-w-48 items-center gap-2 rounded-lg border border-border/70 bg-background/60 px-2.5 text-xs";

/**
 * `kept`: a queued message's attachments, by name only, while you edit it;
 * `files`: the draft's own, which preview: images full size, text highlighted.
 */
export function AttachmentStrip({
  files,
  kept = [],
  onRemove,
  onRemoveKept,
}: {
  files: DraftFile[];
  kept?: { name: string; media_type: string }[];
  onRemove(index: number): void;
  onRemoveKept?(index: number): void;
}) {
  const [all, setAll] = useState(false);
  const [expanded, setExpanded] = useState<ExpandedImages | null>(null);
  const [preview, setPreview] = useState<DraftFile | null>(null);
  if (files.length === 0 && kept.length === 0) return null;
  const items = [...kept.map((k, i) => ({ kept: true as const, k, i })), ...files.map((f, i) => ({ kept: false as const, f, i }))];
  const shown = all || items.length <= VISIBLE_ATTACHMENTS ? items : items.slice(0, VISIBLE_ATTACHMENTS - 1);
  const images = files.filter(isImage).map((f) => ({ src: `data:${f.media_type};base64,${f.data}`, name: f.name }));
  return (
    <div className="flex flex-wrap gap-1.5 px-3 pt-3">
      {shown.map((item) =>
        item.kept ? (
          <span key={`kept-${item.k.name}-${item.i}`} className="group/file relative max-md:inline-flex max-md:items-center max-md:gap-1">
            <span className={TILE}>
              <FileIcon className="size-4 shrink-0 text-muted-foreground" />
              <span className="truncate">{item.k.name || item.k.media_type}</span>
            </span>
            {onRemoveKept && <Remove name={item.k.name || item.k.media_type} onClick={() => onRemoveKept(item.i)} />}
          </span>
        ) : (
          <span key={`${item.f.name}-${item.i}`} className="group/file relative max-md:inline-flex max-md:items-center max-md:gap-1">
            {isImage(item.f) ? (
              <button
                type="button"
                aria-label={`Preview ${item.f.name}`}
                className="block cursor-zoom-in"
                onClick={() => setExpanded({ images, index: files.filter(isImage).indexOf(item.f) })}
              >
                <img src={`data:${item.f.media_type};base64,${item.f.data}`} alt={item.f.name} className="size-14 rounded-lg border border-border/70 object-cover" />
              </button>
            ) : isText(item.f) ? (
              <button type="button" aria-label={`Preview ${item.f.name}`} className={`${TILE} cursor-pointer hover:bg-accent`} onClick={() => setPreview(item.f)}>
                <FileIcon className="size-4 shrink-0 text-muted-foreground" />
                <span className="truncate">{item.f.name}</span>
              </button>
            ) : (
              <span className={TILE}>
                <FileIcon className="size-4 shrink-0 text-muted-foreground" />
                <span className="truncate">{item.f.name}</span>
              </span>
            )}
            <Remove name={item.f.name} onClick={() => onRemove(item.i)} />
          </span>
        ),
      )}
      {shown.length < items.length && (
        <button
          type="button"
          aria-label={`Show ${items.length - shown.length} more attachments`}
          onClick={() => setAll(true)}
          className="flex size-14 items-center justify-center rounded-lg border border-border/70 bg-background/60 text-xs font-medium text-muted-foreground hover:text-foreground"
        >
          +{items.length - shown.length}
        </button>
      )}
      {expanded && <ExpandedImageDialog preview={expanded} onClose={() => setExpanded(null)} />}
      {preview && <FilePreview file={{ name: preview.name, text: text(preview.data) }} onClose={() => setPreview(null)} />}
    </div>
  );
}
