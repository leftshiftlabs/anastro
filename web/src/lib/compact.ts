import { useCallback, useSyncExternalStore } from "react";
import { create } from "zustand";

/** A phone: the sidebar becomes a drawer and the inspector a full-width sheet. */
export const COMPACT_QUERY = "(max-width: 767px)";

export function useMediaQuery(query: string) {
  const subscribe = useCallback(
    (onChange: () => void) => {
      if (typeof window.matchMedia !== "function") return () => {};
      const media = window.matchMedia(query);
      media.addEventListener("change", onChange);
      return () => media.removeEventListener("change", onChange);
    },
    [query],
  );
  return useSyncExternalStore(subscribe, () => typeof window.matchMedia === "function" && window.matchMedia(query).matches);
}

export const useCompact = () => useMediaQuery(COMPACT_QUERY);

/** Whether the sidebar drawer is out, on a phone. Not kept: it starts closed. */
export const useNavDrawer = create<{ open: boolean; setOpen(open: boolean): void }>((set) => ({
  open: false,
  setOpen: (open) => set({ open }),
}));
