export function Home() {
  return (
    <>
      <header className="flex h-11 items-center border-b px-4 font-medium">New thread</header>
      <div className="flex flex-1 items-center justify-center text-muted">
        Select a thread, or start one below.
      </div>
      <div className="p-4">
        <div className="rounded-lg border bg-panel p-3">
          <textarea
            className="w-full resize-none bg-transparent outline-none placeholder:text-muted"
            rows={2}
            placeholder="Steer or reply…"
          />
          <div className="flex justify-end text-xs text-muted">
            <kbd className="font-mono">⌘↵</kbd>
          </div>
        </div>
      </div>
    </>
  );
}
