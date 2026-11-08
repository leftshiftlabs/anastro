import { Outlet } from "@tanstack/react-router";
import { useEffect } from "react";
import { Inspector } from "./inspector";
import { Notices, notify } from "./notices";
import { Sidebar } from "./sidebar";
import { StepUpPrompt } from "./step-up";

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

// Three-panel layout (§15.2): navigation, conversation, inspector.
export function Shell() {
  useAuthError();
  return (
    <div className="grid h-dvh grid-cols-[260px_minmax(0,1fr)_380px] text-sm">
      <Sidebar />
      <main className="flex min-h-0 min-w-0 flex-col">
        <Outlet />
      </main>
      <Inspector />
      <Notices />
      <StepUpPrompt />
    </div>
  );
}
