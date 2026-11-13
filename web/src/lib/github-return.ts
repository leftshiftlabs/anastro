// Leaving for GitHub and coming back: Settings → GitHub for the app's
// manifest flow and installs, Settings → Account for an account link.

const PENDING = "anastro.github.pending";

/** The flow this browser left for GitHub, to tell a returning `code` apart and to know an install's org. */
export type Pending = { kind: "app" | "user" | "install"; state: string; org?: string };

export type Outcome = { ok: boolean; message: string };

export function remember(pending: Pending) {
  sessionStorage.setItem(PENDING, JSON.stringify(pending));
}

export function leaveFor(url: string, pending: Pending) {
  remember(pending);
  window.location.assign(url);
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
