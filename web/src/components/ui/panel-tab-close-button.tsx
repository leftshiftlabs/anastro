import { X } from "lucide-react";
import type { ReactNode } from "react";

/** A tab's icon, turning into its close button while the tab (`group/tab`) is hovered (T3 Code's PanelTabCloseButton). */
export function PanelTabCloseButton({ label, onClick, children }: { label: string; onClick: () => void; children: ReactNode }) {
  return (
    <button
      type="button"
      className="group/close relative flex size-4 max-md:order-last max-md:size-11 shrink-0 cursor-pointer items-center justify-center rounded-sm hover:bg-muted"
      aria-label={label}
      onClick={onClick}
    >
      <span className="relative flex size-3 items-center justify-center group-hover/tab:hidden group-focus-visible/close:hidden max-md:hidden pointer-coarse:hidden">
        {children}
      </span>
      <X className="hidden size-3 group-hover/tab:block group-focus-visible/close:block max-md:block pointer-coarse:block" />
    </button>
  );
}
