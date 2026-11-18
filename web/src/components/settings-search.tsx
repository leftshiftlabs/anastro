// The settings nav's search, as T3 Code's SettingsSidebarNav (MIT; see
// THIRD_PARTY_NOTICES.md): `/` or mod+F to it, arrows and Enter through the
// results, a result opening its page at its row.
import { useNavigate } from "@tanstack/react-router";
import { SearchIcon, XIcon } from "lucide-react";
import { type KeyboardEvent, type ReactNode, useEffect, useRef, useState } from "react";
import { useOnePassword } from "@/lib/org";
import { SETTINGS_SEARCH_ITEMS, SETTINGS_SECTION_LABELS, type SettingsSearchItem, searchSettings } from "@/lib/settings-search";
import { cn } from "@/lib/utils";
import { Button } from "./ui/button";
import { Kbd } from "./ui/kbd";

/** Scroll a setting's row into view, and mark it for a moment. */
export function revealSetting(id: string, tries = 20) {
  const el = document.getElementById(id);
  if (!el) {
    if (tries > 0) setTimeout(() => revealSetting(id, tries - 1), 50);
    return;
  }
  el.scrollIntoView?.({ block: "center" });
  el.setAttribute("data-settings-target", "");
  setTimeout(() => el.removeAttribute("data-settings-target"), 1600);
}

/** The search field over the sections; while it has words, its results take their place. */
export function SettingsSearch({ children }: { children: ReactNode }) {
  const navigate = useNavigate();
  const input = useRef<HTMLInputElement>(null);
  const [query, setQuery] = useState("");
  const [active, setActive] = useState(0);
  const onePassword = useOnePassword();
  const results = searchSettings(query, onePassword ? SETTINGS_SEARCH_ITEMS : SETTINGS_SEARCH_ITEMS.filter((item) => item.to !== "/settings/secrets"));
  const searching = query.trim().length > 0;
  const at = Math.min(active, Math.max(results.length - 1, 0));

  useEffect(() => {
    const onKey = (e: globalThis.KeyboardEvent) => {
      if (e.defaultPrevented || e.isComposing) return;
      const find = e.code === "KeyF" && (e.metaKey || e.ctrlKey) && !e.altKey && !e.shiftKey;
      const slash = e.key === "/" && !e.metaKey && !e.ctrlKey && !e.altKey;
      if (!find && !slash) return;
      const t = e.target;
      if (t instanceof HTMLElement && ((slash && (t.tagName === "INPUT" || t.tagName === "TEXTAREA" || t.isContentEditable)) || t.closest('[role="dialog"], [data-slot$="popup"], [data-keybinding-capture]'))) return;
      e.preventDefault();
      input.current?.focus();
      input.current?.select();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const clear = () => {
    setQuery("");
    setActive(0);
  };
  const open = (item: SettingsSearchItem) => {
    clear();
    void navigate({ to: item.to }).then(() => revealSetting(item.id));
  };
  const onKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.nativeEvent.isComposing || e.keyCode === 229) return;
    if (e.key === "Escape" && searching) {
      e.preventDefault();
      e.stopPropagation();
      clear();
      return;
    }
    if (results.length === 0) return;
    if (e.key === "ArrowDown") {
      e.preventDefault();
      setActive((at + 1) % results.length);
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      setActive((at - 1 + results.length) % results.length);
    } else if (e.key === "Enter") {
      e.preventDefault();
      const r = results[at];
      if (r) open(r);
    }
  };

  return (
    <div className="flex flex-col gap-2">
      <div className="flex h-8 items-center gap-2 rounded-md px-2 py-1.5 text-sm font-medium text-muted-foreground hover:bg-sidebar-row-hover hover:text-foreground max-md:hidden">
        <SearchIcon className="size-4 shrink-0 text-muted-foreground/80" />
        <input
          ref={input}
          type="text"
          value={query}
          onChange={(e) => {
            setQuery(e.currentTarget.value);
            setActive(0);
          }}
          onKeyDown={onKeyDown}
          placeholder="Search"
          aria-label="Search settings"
          role="combobox"
          aria-autocomplete="list"
          aria-expanded={searching && results.length > 0}
          aria-controls={searching && results.length > 0 ? "settings-search-results" : undefined}
          aria-activedescendant={searching && results[at] ? `settings-search-result-${results[at].id}` : undefined}
          className="min-w-0 max-md:text-base flex-1 bg-transparent text-foreground outline-none placeholder:text-muted-foreground"
        />
        {searching ? (
          <Button
            type="button"
            size="icon-xs"
            variant="ghost-muted"
            className="size-5 shrink-0"
            aria-label="Clear settings search"
            onClick={() => {
              clear();
              input.current?.focus();
            }}
          >
            <XIcon className="size-3" />
          </Button>
        ) : (
          <Kbd>/</Kbd>
        )}
      </div>
      {searching && results.length === 0 && (
        <p role="status" className="px-2 py-6 text-center text-xs text-muted-foreground">
          No settings found
        </p>
      )}
      {searching ? (
        results.length > 0 && (
          <div id="settings-search-results" role="listbox" aria-label="Settings search results" className="flex flex-col gap-0.5">
            {results.map((item, i) => (
              <button
                key={item.id}
                type="button"
                id={`settings-search-result-${item.id}`}
                role="option"
                aria-selected={i === at}
                tabIndex={-1}
                ref={i === at ? (el) => el?.scrollIntoView?.({ block: "nearest" }) : undefined}
                onMouseMove={() => setActive(i)}
                onClick={() => open(item)}
                className={cn(
                  "flex min-h-10 w-full cursor-pointer flex-col items-start justify-center rounded-(--control-radius) px-2.5 py-1 text-left outline-none hover:bg-sidebar-row-hover",
                  i === at && "bg-accent",
                )}
              >
                <span className="block w-full truncate text-sm font-medium text-foreground">{item.title}</span>
                <span className="block w-full truncate text-2xs text-muted-foreground/75">{SETTINGS_SECTION_LABELS[item.to]}</span>
              </button>
            ))}
          </div>
        )
      ) : (
        children
      )}
    </div>
  );
}
