// The Browser tab's DevTools (§15.3): Chrome's own DevTools frontend (public/devtools, see
// scripts/vendor-devtools-frontend.mjs), framed beside the page and connected to that page's own DevTools socket.
// Each copy open anywhere is a session of its own on the page, so DevTools on your laptop and your phone see the
// same console and the same pauses. Its settings live in localStorage under "devtools:", which goes at sign-out.

import { bindSensitiveAccountUrl, registerSensitiveStateCleanup } from "./account-generation";
import { DEVTOOLS_FRONTEND } from "./devtools-frontend";

const PREFIX = "devtools:";

/** The DevTools page for one of a machine's pages, its target ID from the browser's socket. */
export function devtoolsUrl(machine: string, target: string, loc: Location = window.location): string {
  const socket = bindSensitiveAccountUrl(`/v1/machines/${machine}/browser/pages/${target}`);
  const params = new URLSearchParams({ [loc.protocol === "https:" ? "wss" : "ws"]: `${loc.host}${socket}` });
  return `${DEVTOOLS_FRONTEND}?${params}`;
}

/** DevTools' theme to match the app's, before it loads; it reads it once. */
export function setDevtoolsTheme(theme: "light" | "dark") {
  try {
    localStorage.setItem(`${PREFIX}ui-theme`, JSON.stringify(theme === "dark" ? "dark" : "default"));
  } catch {
    // Its own default (the system's) then.
  }
}

/** Forget DevTools' settings, its console history among them. */
export function clearDevtoolsStorage() {
  try {
    const keys = Array.from({ length: localStorage.length }, (_, i) => localStorage.key(i)).filter((k) => k?.startsWith(PREFIX));
    for (const k of keys) localStorage.removeItem(k!);
  } catch {
    // Nothing kept, or nothing to reach.
  }
}

registerSensitiveStateCleanup(clearDevtoolsStorage);
