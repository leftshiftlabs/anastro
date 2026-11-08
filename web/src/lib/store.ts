import { create } from "zustand";
import { persist } from "zustand/middleware";

export type InspectorTab = "diff" | "files" | "term" | "plan" | "machine";

/** Local UI state only (§15.1): which org you're in, the inspector, composer drafts. */
type Ui = {
  org?: string;
  theme: "dark" | "light";
  inspector: { tab: InspectorTab; machine?: string };
  drafts: Record<string, string>;
  setOrg(org: string): void;
  setTheme(theme: "dark" | "light"): void;
  inspect(tab: InspectorTab, machine?: string): void;
  setDraft(key: string, text: string): void;
};

export const useUi = create<Ui>()(
  persist(
    (set) => ({
      theme: "dark",
      inspector: { tab: "machine" },
      drafts: {},
      setOrg: (org) => set({ org }),
      setTheme: (theme) => set({ theme }),
      inspect: (tab, machine) => set((s) => ({ inspector: { tab, machine: machine ?? s.inspector.machine } })),
      setDraft: (key, text) =>
        set((s) => {
          const drafts = { ...s.drafts };
          if (text) drafts[key] = text;
          else delete drafts[key];
          return { drafts };
        }),
    }),
    { name: "anastro.ui", partialize: (s) => ({ org: s.org, theme: s.theme, drafts: s.drafts }) },
  ),
);
