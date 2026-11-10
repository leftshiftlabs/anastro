import { ChevronLeftIcon, ChevronRightIcon, XIcon } from "lucide-react";
import { type KeyboardEvent, useRef, useState } from "react";
import { Button } from "../ui/button";
import { Dialog, DialogPopup, DialogTitle } from "../ui/dialog";
import { ZoomableImage, type ZoomableImageHandle } from "./zoomable-image";

export type ExpandedImages = { images: { src: string; name: string }[]; index: number };

/** A message's images full size, one at a time, with arrows between them (T3 Code's `ExpandedImageDialog`). */
export function ExpandedImageDialog({ preview, onClose }: { preview: ExpandedImages; onClose(): void }) {
  const [offset, setOffset] = useState(0);
  const [failed, setFailed] = useState<string | null>(null);
  const zoomable = useRef<ZoomableImageHandle>(null);
  const closeButton = useRef<HTMLButtonElement>(null);
  const [returnFocus] = useState(() => (document.activeElement instanceof HTMLElement ? document.activeElement : null));
  const count = preview.images.length;
  // `%` keeps the dividend's sign, and a negative index would blank the dialog.
  const index = count > 0 ? (((preview.index + offset) % count) + count) % count : 0;
  const item = preview.images[index];

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.defaultPrevented) return;
    if (zoomable.current?.pan(event.key)) {
      event.preventDefault();
      event.stopPropagation();
      return;
    }
    if (count <= 1 || (event.key !== "ArrowLeft" && event.key !== "ArrowRight")) return;
    event.preventDefault();
    event.stopPropagation();
    setOffset((o) => o + (event.key === "ArrowLeft" ? -1 : 1));
  };

  if (!item) return null;
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogPopup
        variant="media"
        showCloseButton={false}
        bottomStickOnMobile={false}
        className="row-start-1 h-full max-h-[92vh] w-[92vw] max-w-[92vw] items-center justify-center overflow-visible [--media-height:min(86vh,calc(100vh-160px))] [--media-width:92vw] sm:[--media-width:calc(92vw-96px)]"
        onKeyDown={onKeyDown}
        initialFocus={closeButton}
        finalFocus={() => returnFocus}
        onClick={(event) => {
          if (event.target === event.currentTarget) onClose();
        }}
      >
        <DialogTitle className="sr-only">Expanded image preview</DialogTitle>
        <Button
          ref={closeButton}
          size="icon-sm"
          variant="media-close"
          className="absolute top-0 right-0 z-20"
          onClick={onClose}
          aria-label="Close image preview"
        >
          <XIcon />
        </Button>
        {count > 1 && (
          <Button
            size="icon"
            variant="media-navigation"
            className="top-auto bottom-0 left-0 translate-y-0 sm:top-1/2 sm:bottom-auto sm:-translate-y-1/2"
            aria-label="Previous media"
            onClick={() => setOffset((o) => o - 1)}
          >
            <ChevronLeftIcon className="size-5" />
          </Button>
        )}
        <div className="relative isolate z-10 flex max-h-full max-w-(--media-width) flex-col items-center">
          {failed === item.src ? (
            <div
              role="alert"
              className="flex h-48 w-[min(var(--media-width),32rem)] flex-col items-center justify-center rounded-lg border border-border/70 bg-black p-6 text-center text-sm text-white shadow-2xl"
            >
              Image unavailable.
            </div>
          ) : (
            <ZoomableImage ref={zoomable} key={`${index}:${item.src}`} src={item.src} name={item.name} onError={() => setFailed(item.src)} />
          )}
          <div className="mt-2 flex max-w-(--media-width) items-center justify-center gap-1.5 text-xs text-white/80 max-sm:px-10">
            <span className="truncate" aria-live="polite" aria-atomic="true">
              {item.name}
              {count > 1 ? ` (${index + 1}/${count})` : ""}
            </span>
          </div>
        </div>
        {count > 1 && (
          <Button
            size="icon"
            variant="media-navigation"
            className="top-auto right-0 bottom-0 translate-y-0 sm:top-1/2 sm:bottom-auto sm:-translate-y-1/2"
            aria-label="Next media"
            onClick={() => setOffset((o) => o + 1)}
          >
            <ChevronRightIcon className="size-5" />
          </Button>
        )}
      </DialogPopup>
    </Dialog>
  );
}
