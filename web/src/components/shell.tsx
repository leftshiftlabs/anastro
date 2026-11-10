import { Outlet } from "@tanstack/react-router";
import { useEffect, useRef, useState } from "react";
import { useUi } from "@/lib/store";
import { cn } from "@/lib/utils";
import { Inspector, useInspectorShortcuts } from "./inspector";
import { Notices, notify } from "./notices";
import { Sidebar } from "./sidebar";
import { StepUpPrompt } from "./step-up";
import { TooltipProvider } from "./ui/tooltip";

/** An OIDC link or re-authentication that failed comes back with `auth_error`. */
function useAuthError() {
  useEffect(() => {
    const url = new URL(window.location.href);
    const error = url.searchParams.get("auth_error");
    if (!error) return;
    notify(error);
    url.searchParams.delete("auth_error");
    window.history.replaceState(window.history.state, "", url);
  }, []);
}

const MIN_PANEL = 360;
const MIN_CHAT = 360;

// Three-panel layout (§15.2): navigation, conversation, inspector.
export function Shell() {
  useAuthError();
  useInspectorShortcuts();
  const panel = useUi((s) => s.panel);
  // Maximized, the panel takes the chat's room (T3 Code's ChatView).
  const maximized = panel.open && !!panel.maximized;
  return (
    <TooltipProvider delay={400}>
      <div className="flex h-dvh text-sm">
        <Sidebar />
        <main
          className={cn("flex min-h-0 min-w-0 flex-col overflow-x-hidden bg-background", maximized ? "w-0 flex-none" : "flex-1")}
          data-chat-column-maximized-away={maximized}
        >
          <Outlet />
        </main>
        {panel.open && <RightPanel width={panel.width} maximized={maximized} />}
        <Notices />
        <StepUpPrompt />
      </div>
    </TooltipProvider>
  );
}

/** The inspector, resizable from its left edge; its width is kept per thread once a drag ends. */
function RightPanel({ width, maximized }: { width: number; maximized: boolean }) {
  const setPanel = useUi((s) => s.setPanel);
  const [drag, setDrag] = useState<number | null>(null);
  const start = useRef<{ x: number; width: number } | null>(null);
  const max = () => Math.max(MIN_PANEL, Math.min(window.innerWidth * 0.7, window.innerWidth - 256 - MIN_CHAT));
  const dragging = drag !== null;
  const end = () => {
    if (!start.current) return;
    start.current = null;
    if (drag !== null) setPanel({ width: drag });
    setDrag(null);
  };
  return (
    <aside
      className={cn("relative flex h-full min-w-0 flex-col border-l bg-background", maximized ? "flex-1" : "shrink-0")}
      style={maximized ? undefined : { width: Math.min(drag ?? width, max()) }}
      aria-label="Inspector"
      data-preview-panel-mode="inline"
      data-preview-panel-maximized={maximized}
    >
      {!maximized && (
        <div
          role="separator"
          aria-orientation="vertical"
          aria-label="Resize the panel"
          className="group absolute inset-y-0 -left-1 z-10 w-2 cursor-col-resize"
          onPointerDown={(e) => {
            e.currentTarget.setPointerCapture(e.pointerId);
            start.current = { x: e.clientX, width: Math.min(width, max()) };
            setDrag(start.current.width);
          }}
          onPointerMove={(e) => {
            if (!start.current) return;
            const next = start.current.width + (start.current.x - e.clientX);
            setDrag(Math.round(Math.max(MIN_PANEL, Math.min(next, max()))));
          }}
          onPointerUp={end}
          onPointerCancel={end}
          onLostPointerCapture={end}
        >
          <span
            className={cn(
              "absolute inset-y-0 left-1 w-px transition-colors group-hover:bg-border",
              dragging && "bg-primary/60 group-hover:bg-primary/60",
            )}
          />
        </div>
      )}
      <Inspector />
    </aside>
  );
}
