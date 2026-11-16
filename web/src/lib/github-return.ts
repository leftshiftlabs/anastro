// Leaving for GitHub and coming back: Settings → GitHub for the app's
// manifest flow and installs, Settings → Account for an account link.
import { desktop } from "@/lib/desktop";

const PENDING = "anastro.github.pending";

/**
 * The flow this browser left for GitHub, to tell a returning `code` apart and to know an install's org.
 * With `claim`, the tunnel's redirect store kept GitHub's return, which this claims over iroh (§11.5).
 */
export type Pending = { kind: "app" | "user" | "install"; state: string; org?: string; claim?: string };

export type Outcome = { ok: boolean; message: string };

export function remember(pending: Pending) {
  sessionStorage.setItem(PENDING, JSON.stringify(pending));
}

export function leaveFor(url: string, pending: Pending) {
  remember(pending);
  // An account link comes back to the apps through `anastro://`: start it
  // where only this app receives that link (§11.5).
  if (desktop && pending.kind === "user") desktop.openAuth(url);
  else window.location.assign(url);
}

export function takePending(): Pending | undefined {
  const raw = sessionStorage.getItem(PENDING);
  sessionStorage.removeItem(PENDING);
  try {
    return raw ? (JSON.parse(raw) as Pending) : undefined;
  } catch {
    return undefined;
  }
}

const INSTALLING = "anastro.github.installing";

/**
 * An install under way in another tab or the system browser. GitHub's setup
 * redirect can't reach the desktop and phone apps or a local proxy, so the
 * page finishes it with this state when it's back in front.
 */
export type Installing = { state: string; org: string; at: number };

/** Installs' states last an hour on the cluster. */
const INSTALL_TTL_MS = 60 * 60 * 1000;

export function rememberInstall(installing: Installing) {
  sessionStorage.setItem(INSTALLING, JSON.stringify(installing));
}

export function installing(org: string): Installing | undefined {
  try {
    const raw = sessionStorage.getItem(INSTALLING);
    const i = raw ? (JSON.parse(raw) as Installing) : undefined;
    if (!i || Date.now() - i.at > INSTALL_TTL_MS) {
      forgetInstall();
      return undefined;
    }
    return i.org === org ? i : undefined;
  } catch {
    return undefined;
  }
}

export function forgetInstall() {
  sessionStorage.removeItem(INSTALLING);
}
