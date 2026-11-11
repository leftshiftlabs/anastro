// F6 and Shift+F6 move the focus between the sidebar, the chat and the
// right panel, as T3 Code's workspaceFocus.ts (MIT; see THIRD_PARTY_NOTICES.md):
// back to where it last was in each, else to its first control.
import { useEffect } from "react";
import { matches } from "./keybindings";

const AREA = "[data-workspace-area]";
const FOCUSABLE = 'textarea:not(:disabled), input:not(:disabled), button:not(:disabled), a[href], select:not(:disabled), [contenteditable="true"], [tabindex]:not([tabindex="-1"])';
const MODAL = '[role="dialog"], [role="alertdialog"], [aria-modal="true"]';

/** Props that make an element one stop of the cycle; `order` is its place in it. */
export function workspaceArea(name: string, order: number) {
  return { "data-workspace-area": name, "data-workspace-order": order, tabIndex: -1 } as const;
}

const shown = (el: HTMLElement) => {
  if (!el.isConnected || el.closest('[hidden], [inert], [data-chat-column-maximized-away="true"]')) return false;
  const style = getComputedStyle(el);
  return style.display !== "none" && style.visibility !== "hidden";
};

const last = new Map<string, HTMLElement>();

function remember(e: FocusEvent) {
  const el = e.target instanceof HTMLElement ? e.target : null;
  const area = el?.closest<HTMLElement>(AREA);
  if (el && area) last.set(area.dataset.workspaceArea!, el);
}

/** Move the focus to the next area (1) or the previous (-1); not out of a dialog. */
export function moveWorkspaceFocus(direction: 1 | -1): boolean {
  if (document.querySelector(MODAL)) return false;
  const areas = [...document.querySelectorAll<HTMLElement>(AREA)]
    .filter(shown)
    .sort((a, b) => Number(a.dataset.workspaceOrder) - Number(b.dataset.workspaceOrder));
  if (areas.length === 0) return false;
  const at = areas.findIndex((a) => a.contains(document.activeElement));
  const next = areas[at < 0 ? (direction === 1 ? 0 : areas.length - 1) : (at + direction + areas.length) % areas.length];
  const kept = last.get(next.dataset.workspaceArea!);
  const target =
    (kept && next.contains(kept) && shown(kept) ? kept : null) ??
    next.querySelector<HTMLElement>('textarea[aria-label="Message"]') ??
    [...next.querySelectorAll<HTMLElement>(FOCUSABLE)].find(shown) ??
    next;
  target.focus();
  return true;
}

/** The keys, on the window before anything else has them (a terminal keeps F6 otherwise); mounted by the shell. */
export function useWorkspaceFocus() {
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const direction = matches("workspace.focusNext", e) ? 1 : matches("workspace.focusPrevious", e) ? -1 : 0;
      if (!direction) return;
      e.preventDefault();
      e.stopPropagation();
      moveWorkspaceFocus(direction);
    };
    window.addEventListener("keydown", onKey, true);
    document.addEventListener("focusin", remember);
    return () => {
      window.removeEventListener("keydown", onKey, true);
      document.removeEventListener("focusin", remember);
    };
  }, []);
}
