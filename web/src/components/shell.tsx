import { Outlet } from "@tanstack/react-router";
import { StatusBadge } from "./status-badge";

const inspectorTabs = ["Diff", "Files", "Term", "Plan", "Machine"];

// Three-panel layout (§15.2): navigation, conversation, inspector.
export function Shell() {
  return (
    <div className="grid h-dvh grid-cols-[260px_1fr_360px] text-sm">
      <aside className="flex flex-col border-r bg-panel">
        <button
          type="button"
          className="m-3 flex items-center justify-between rounded-md border px-3 py-1.5 text-muted hover:text-foreground"
        >
          Search
          <kbd className="font-mono text-xs">⌘K</kbd>
        </button>
        <nav className="flex-1 space-y-5 overflow-y-auto px-3 py-2">
          <Section title="Projects" empty="No projects yet" />
          <Section title="Machines" empty="No machines" />
          <Section title="Ops" empty="Fleet · Audit" />
        </nav>
        <footer className="border-t px-3 py-2">
          <StatusBadge />
        </footer>
      </aside>

      <main className="flex min-w-0 flex-col">
        <Outlet />
      </main>

      <aside className="flex flex-col border-l bg-panel">
        <div className="flex gap-1 border-b px-2 py-1.5">
          {inspectorTabs.map((tab, i) => (
            <span
              key={tab}
              className={i === 0 ? "rounded px-2 py-1 text-foreground" : "rounded px-2 py-1 text-muted"}
            >
              {tab}
            </span>
          ))}
        </div>
        <div className="flex flex-1 items-center justify-center text-muted">Nothing to inspect</div>
      </aside>
    </div>
  );
}

function Section({ title, empty }: { title: string; empty: string }) {
  return (
    <div>
      <h2 className="mb-1.5 text-xs font-medium tracking-wide text-muted uppercase">{title}</h2>
      <p className="text-muted">{empty}</p>
    </div>
  );
}
