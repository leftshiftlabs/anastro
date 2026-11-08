import { Outlet } from "@tanstack/react-router";
import { Inspector } from "./inspector";
import { Notices } from "./notices";
import { Sidebar } from "./sidebar";

// Three-panel layout (§15.2): navigation, conversation, inspector.
export function Shell() {
  return (
    <div className="grid h-dvh grid-cols-[260px_minmax(0,1fr)_380px] text-sm">
      <Sidebar />
      <main className="flex min-h-0 min-w-0 flex-col">
        <Outlet />
      </main>
      <Inspector />
      <Notices />
    </div>
  );
}
