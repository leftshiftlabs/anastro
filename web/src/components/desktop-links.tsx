import { useRouter } from "@tanstack/react-router";
import { useQueryClient } from "@tanstack/react-query";
import { useEffect } from "react";
import { desktop } from "@/lib/desktop";

/** A link to another site, which the desktop and phone apps open in the system browser. */
export function outsideLink(href: string): string | undefined {
  let url: URL;
  try {
    url = new URL(href, window.location.href);
  } catch {
    return undefined;
  }
  const web = url.protocol === "http:" || url.protocol === "https:";
  if (url.protocol === "mailto:" || (web && url.origin !== window.location.origin)) return url.href;
  return undefined;
}

/**
 * In the desktop app, goes where an `anastro://` link or a clicked notification says,
 * and opens links to other sites in the system browser: the app's window doesn't open
 * new windows (on iOS not at all).
 */
export function DesktopLinks() {
  const router = useRouter();
  const queries = useQueryClient();
  useEffect(() => desktop?.onLink((path) => router.history.push(path)), [router]);
  useEffect(() => {
    const app = desktop;
    if (!app) return;
    return router.subscribe("onResolved", ({ toLocation }) => app.rememberPath(toLocation.href));
  }, [router]);
  useEffect(() => desktop?.onReconnect(() => { void queries.invalidateQueries(); }), [queries]);
  useEffect(() => {
    const app = desktop;
    if (!app) return;
    const click = (e: MouseEvent) => {
      if (e.button !== 0) return;
      const a = e.target instanceof Element ? e.target.closest("a[href]") : null;
      const href = a?.getAttribute("href");
      const url = href ? outsideLink(href) : undefined;
      if (!url) return;
      e.preventDefault();
      app.openExternal(url);
    };
    const open = window.open;
    window.open = (target?: string | URL, ...rest) => {
      const url = target === undefined ? undefined : outsideLink(String(target));
      if (!url) return open.call(window, target, ...rest);
      app.openExternal(url);
      return null;
    };
    document.addEventListener("click", click, true);
    return () => {
      document.removeEventListener("click", click, true);
      window.open = open;
    };
  }, []);
  return null;
}
