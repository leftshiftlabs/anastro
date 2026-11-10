// The command palette's items and search, as T3 Code's CommandPalette.logic.ts (MIT; see THIRD_PARTY_NOTICES.md).
import type { ReactNode } from "react";

export const RECENT_THREAD_LIMIT = 12;

type Base = {
  value: string;
  title: ReactNode;
  /** What a query matches, the first the strongest. */
  searchTerms: string[];
  icon?: ReactNode;
  description?: ReactNode;
  /** Trailing, as "3m ago". */
  timestamp?: string;
  shortcut?: string;
  /** For ranking equally good matches: newer first. */
  recency?: number;
};

export type PaletteAction = Base & { kind: "action"; run(): void };
export type PaletteSubmenu = Base & { kind: "submenu"; groups: PaletteGroup[] };
export type PaletteItem = PaletteAction | PaletteSubmenu;
export type PaletteGroup = { value: string; label: string; items: PaletteItem[] };

const normalize = (text: string) => text.toLowerCase().replace(/\s+/g, " ").trim();

function fieldRank(field: string, query: string, tokens: string[]): number {
  const f = normalize(field);
  if (!f || !tokens.every((t) => f.includes(t))) return Number.NEGATIVE_INFINITY;
  if (f === query) return 3;
  if (f.startsWith(query)) return 2;
  if (f.includes(query)) return 1;
  return 0;
}

function rank(item: PaletteItem, query: string, tokens: string[]): number {
  const terms = item.searchTerms.filter((t) => t.length > 0);
  for (const [i, term] of terms.entries()) {
    const r = fieldRank(term, query, tokens);
    if (r === Number.NEGATIVE_INFINITY) continue;
    if (i === 0 && item.recency !== undefined) return 1_000 + Number(r === 3);
    return 1_000 - i * 100 + r;
  }
  return 0;
}

export function rootGroups(actions: PaletteItem[], recentThreads: PaletteItem[]): PaletteGroup[] {
  const groups: PaletteGroup[] = [];
  if (actions.length > 0) groups.push({ value: "actions", label: "Actions", items: actions });
  if (recentThreads.length > 0) groups.push({ value: "recent-threads", label: "Recent Threads", items: recentThreads });
  return groups;
}

/**
 * What the palette lists for `query`: everything shown when it's empty;
 * otherwise the matches, best first, with every project and thread
 * searchable at the root. A leading `>` searches the actions alone.
 */
export function filterGroups({
  groups,
  query,
  inSubmenu,
  projects,
  threads,
}: {
  groups: PaletteGroup[];
  query: string;
  inSubmenu: boolean;
  projects: PaletteItem[];
  threads: PaletteItem[];
}): PaletteGroup[] {
  const actionsOnly = query.startsWith(">");
  const q = normalize(actionsOnly ? query.slice(1) : query);
  if (!q) return actionsOnly ? groups.filter((g) => g.value === "actions") : groups;
  const tokens = q.split(" ");
  const searched = actionsOnly
    ? groups.filter((g) => g.value === "actions")
    : inSubmenu
      ? groups
      : groups.filter((g) => g.value !== "recent-threads");
  if (!inSubmenu && !actionsOnly) {
    if (projects.length > 0) searched.push({ value: "projects-search", label: "Projects", items: projects });
    if (threads.length > 0) searched.push({ value: "threads-search", label: "Threads", items: threads });
  }
  return searched.flatMap((g) => {
    const items = g.items
      .map((item, index) => ({ item, index }))
      .filter(({ item }) => {
        const haystack = normalize(item.searchTerms.join(" "));
        return tokens.every((t) => haystack.includes(t));
      })
      .map((e) => ({ ...e, rank: rank(e.item, q, tokens) }))
      .sort((a, b) => b.rank - a.rank || (b.item.recency ?? 0) - (a.item.recency ?? 0) || a.index - b.index)
      .map((e) => e.item);
    return items.length > 0 ? [{ ...g, items }] : [];
  });
}
