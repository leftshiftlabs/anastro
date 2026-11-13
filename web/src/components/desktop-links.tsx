import { useRouter } from "@tanstack/react-router";
import { useEffect } from "react";
import { desktop } from "@/lib/desktop";

/** In the desktop app, goes where an `anastro://` link or a clicked notification says. */
export function DesktopLinks() {
  const router = useRouter();
  useEffect(() => desktop?.onLink((path) => router.history.push(path)), [router]);
  return null;
}
