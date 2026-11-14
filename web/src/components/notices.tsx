import { X } from "lucide-react";
import { create } from "zustand";
import { registerSensitiveStateCleanup } from "@/lib/account-generation";

type Notice = { id: number; text: string };
const noticeTimers = new Set<ReturnType<typeof setTimeout>>();

const useNotices = create<{ list: Notice[]; push(text: string): void; drop(id: number): void }>()((set) => ({
  list: [],
  push: (text) => {
    const id = Date.now() + Math.random();
    set((s) => ({ list: [...s.list.slice(-3), { id, text }] }));
    const timer = setTimeout(() => {
      noticeTimers.delete(timer);
      set((s) => ({ list: s.list.filter((n) => n.id !== id) }));
    }, 8_000);
    noticeTimers.add(timer);
  },
  drop: (id) => set((s) => ({ list: s.list.filter((n) => n.id !== id) })),
}));

function clearNotices() {
  for (const timer of noticeTimers) clearTimeout(timer);
  noticeTimers.clear();
  useNotices.setState({ list: [] });
}

registerSensitiveStateCleanup(clearNotices);

/** Report a failed action where nothing else on screen would. */
export const notify = (text: string) => useNotices.getState().push(text);

export function Notices() {
  const { list, drop } = useNotices();
  return (
    <div className="pointer-events-none fixed right-4 bottom-4 z-50 flex flex-col gap-2">
      {list.map((n) => (
        <div
          key={n.id}
          role="alert"
          className="pointer-events-auto flex max-w-sm items-start gap-2 rounded-md border border-red-500/40 bg-card px-3 py-2 text-sm shadow-lg"
        >
          <span className="flex-1">{n.text}</span>
          <button type="button" aria-label="Dismiss" onClick={() => drop(n.id)} className="text-muted-foreground">
            <X className="size-4" />
          </button>
        </div>
      ))}
    </div>
  );
}
