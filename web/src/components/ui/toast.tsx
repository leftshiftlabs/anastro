"use client";

// T3 Code's toasts (MIT; see THIRD_PARTY_NOTICES.md): ui/toast.tsx's stacked
// toasts, simpler, and its anchored ones (anchoredCopyToast.ts) for "Copied!".
import { Toast } from "@base-ui/react/toast";
import { CircleCheckIcon, XIcon } from "lucide-react";
import type { ReactNode } from "react";

const toastManager = Toast.createToastManager();
const anchoredToastManager = Toast.createToastManager();

export const ANCHORED_COPY_TOAST_TIMEOUT_MS = 1000;

/** "Copied!" in a tooltip at what you clicked, for a second (T3 Code's showAnchoredCopySuccessToast). */
export function showCopiedToast(anchor: Element | null) {
  if (!anchor) return;
  anchoredToastManager.add({
    title: "Copied!",
    timeout: ANCHORED_COPY_TOAST_TIMEOUT_MS,
    positionerProps: { anchor },
  });
}

/** "Thread ID copied", with what was, at the top right (T3 Code's copy toasts). */
export function showCopiedNotice(title: string, description?: string) {
  toastManager.add({ type: "success", title, description });
}

/** A toast at the top right (T3 Code's in-app notifications). */
export function showToast(title: string, description?: string) {
  toastManager.add({ type: "info", title, description });
}

function Toasts() {
  const { toasts } = Toast.useToastManager();
  return (
    <Toast.Portal data-slot="toast-portal">
      <Toast.Viewport
        className="fixed top-[calc(--spacing(4)+var(--workspace-topbar-height))] right-4 z-100 flex w-[calc(100%-2rem)] max-w-90 flex-col gap-2 outline-none sm:right-8"
        data-slot="toast-viewport"
      >
        {toasts.map((toast) => (
          <Toast.Root
            key={toast.id}
            toast={toast}
            swipeDirection={["right", "up"]}
            className="dropdown-glass relative w-full rounded-lg text-popover-foreground shadow-xl shadow-black/25 transition-[transform,opacity] duration-300 select-none data-ending-style:translate-x-[calc(100%+2rem)] data-ending-style:opacity-0 data-starting-style:translate-x-[calc(100%+2rem)]"
          >
            <Toast.Content className="pointer-events-auto flex items-start gap-2 py-3 ps-3.5 pe-9 text-sm">
              {toast.type === "success" && <CircleCheckIcon aria-hidden className="h-lh w-4 shrink-0 text-success" />}
              <div className="flex min-w-0 flex-col gap-0.5">
                <Toast.Title className="min-w-0 font-medium wrap-break-word" data-slot="toast-title" />
                <Toast.Description className="min-w-0 truncate text-xs text-muted-foreground" data-slot="toast-description" />
              </div>
            </Toast.Content>
            <Toast.Close
              aria-label="Dismiss notification"
              className="absolute top-2.5 right-2.5 flex size-5 cursor-pointer items-center justify-center rounded-full text-muted-foreground hover:bg-foreground/10 hover:text-foreground"
            >
              <XIcon className="size-3" strokeWidth={2.25} />
            </Toast.Close>
          </Toast.Root>
        ))}
      </Toast.Viewport>
    </Toast.Portal>
  );
}

function AnchoredToasts() {
  const { toasts } = Toast.useToastManager();
  return (
    <Toast.Portal data-slot="toast-portal-anchored">
      <Toast.Viewport className="outline-none" data-slot="toast-viewport-anchored">
        {toasts.map((toast) =>
          toast.positionerProps?.anchor ? (
            <Toast.Positioner key={toast.id} toast={toast} sideOffset={4} className="z-100" data-slot="toast-positioner">
              <Toast.Root
                toast={toast}
                className="dropdown-glass relative rounded-md text-xs text-popover-foreground shadow-xl shadow-black/25 transition-[scale,opacity] data-ending-style:scale-98 data-ending-style:opacity-0 data-starting-style:scale-98 data-starting-style:opacity-0"
              >
                <Toast.Content className="pointer-events-auto px-2 py-1">
                  <Toast.Title data-slot="toast-title" />
                </Toast.Content>
              </Toast.Root>
            </Toast.Positioner>
          ) : null,
        )}
      </Toast.Viewport>
    </Toast.Portal>
  );
}

/** Both kinds of toast, for the app. */
export function ToastProvider({ children }: { children: ReactNode }) {
  return (
    <Toast.Provider toastManager={toastManager}>
      <Toast.Provider toastManager={anchoredToastManager}>
        {children}
        <AnchoredToasts />
      </Toast.Provider>
      <Toasts />
    </Toast.Provider>
  );
}
