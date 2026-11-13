import { useRouter } from "@tanstack/react-router";
import { useQueryClient } from "@tanstack/react-query";
import { useEffect } from "react";
import { desktop } from "@/lib/desktop";

/** In the desktop app, goes where an `anastro://` link or a clicked notification says. */
export function DesktopLinks() {
  const router = useRouter();
  const queries = useQueryClient();
  useEffect(() => desktop?.onLink((path) => router.history.push(path)), [router]);
  useEffect(() => desktop?.onReconnect(() => { void queries.invalidateQueries(); }), [queries]);
  return null;
}
