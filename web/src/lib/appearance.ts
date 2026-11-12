// Settings → Appearance put on the page, as T3 Code's appInit,
// appearanceContrast.ts and appearanceFonts.ts (MIT; see THIRD_PARTY_NOTICES.md):
// light, dark or the system's, the contrast, and the fonts.
import { useEffect, useSyncExternalStore } from "react";
import { type AppearanceMode, useSettings } from "./settings";
import { useUi } from "./store";

export const DEFAULT_SANS_FONT_STACK = '"Hanken Grotesk Variable", -apple-system, BlinkMacSystemFont, "Segoe UI", system-ui, sans-serif';
export const DEFAULT_CODE_FONT_STACK = 'ui-monospace, "SF Mono", "SFMono-Regular", Menlo, Consolas, "Liberation Mono", monospace';

function quoteFamily(name: string): string {
  const bare = name.trim();
  if (!bare) return "";
  if (/^(['"]).*\1$/.test(bare) || /^[a-zA-Z][a-zA-Z0-9-]*$/.test(bare)) return bare;
  return `"${bare.replaceAll('"', "")}"`;
}

/** A font list as you typed it, each name quoted as CSS needs, before `fallback`; none for blank. */
export function fontStack(custom: string, fallback: string): string | null {
  const families = custom.split(",").map(quoteFamily).filter(Boolean);
  return families.length ? `${families.join(", ")}, ${fallback}` : null;
}

function subscribeDark(onChange: () => void) {
  if (typeof window.matchMedia !== "function") return () => {};
  const media = window.matchMedia("(prefers-color-scheme: dark)");
  media.addEventListener("change", onChange);
  return () => media.removeEventListener("change", onChange);
}
const systemDark = () => typeof window.matchMedia === "function" && window.matchMedia("(prefers-color-scheme: dark)").matches;

/** The theme a mode shows now. */
export function useResolvedTheme(mode: AppearanceMode): "light" | "dark" {
  const dark = useSyncExternalStore(subscribeDark, systemDark);
  return mode === "system" ? (dark ? "dark" : "light") : mode;
}

/** Put the appearance settings on the document; mounted once, by the shell. */
export function useApplyAppearance() {
  const s = useSettings();
  const theme = useResolvedTheme(s.appearance);
  useEffect(() => {
    if (useUi.getState().theme !== theme) useUi.getState().setTheme(theme);
    document.documentElement.classList.toggle("dark", theme === "dark");
  }, [theme]);
  useEffect(() => {
    const root = document.documentElement.style;
    root.setProperty("--appearance-contrast-base", `${Math.min(s.contrast, 100)}%`);
    root.setProperty("--appearance-contrast-boost", `${Math.max(s.contrast - 100, 0)}%`);
    root.setProperty("--appearance-contrast-border-boost", `${Math.max(s.contrast - 100, 0) / 4}%`);
  }, [s.contrast]);
  useEffect(() => {
    const root = document.documentElement.style;
    const fonts: [string, string, string][] = [
      ["--font-sans", s.fontSans, DEFAULT_SANS_FONT_STACK],
      ["--font-mono", s.fontCode, DEFAULT_CODE_FONT_STACK],
      ["--font-prompt", s.fontPrompt, "var(--font-sans)"],
      // xterm takes the list as it is, so not through a variable.
      ["--font-terminal", s.fontTerminal, fontStack(s.fontCode, DEFAULT_CODE_FONT_STACK) ?? DEFAULT_CODE_FONT_STACK],
    ];
    for (const [name, custom, fallback] of fonts) {
      const stack = fontStack(custom, fallback);
      if (stack) root.setProperty(name, stack);
      else root.removeProperty(name);
    }
  }, [s.fontSans, s.fontCode, s.fontPrompt, s.fontTerminal]);
}
