let generation = 0;
let accountBinding: string | undefined;
let sensitiveStateResetter: (() => void) | undefined;
let accountInvalidationHandler: (() => void) | undefined;
const sensitiveStateCleanups = new Set<() => void>();
const ACCOUNT_BINDING_QUERY = "anastro_account_binding";

/** Capture before account-owned asynchronous work. */
export const sensitiveStateLease = () => generation;

/** Check that logout or an identity change has not crossed the work. */
export const sensitiveStateLeaseIsCurrent = (lease: number) => lease === generation;

/** Invalidate work started for the previous authenticated account. */
export const invalidateSensitiveStateLeases = () => {
  generation++;
};

/** The non-secret web-session identity attached to protected UI requests. */
export const sensitiveAccountBinding = () => accountBinding;

/** Add the loaded-session binding to a browser transport that cannot set headers. */
export function bindSensitiveAccountUrl(value: string) {
  if (!accountBinding) return value;
  const absolute = new URL(value, window.location.origin);
  absolute.searchParams.set(ACCOUNT_BINDING_QUERY, accountBinding);
  return /^[a-z][a-z0-9+.-]*:/i.test(value) ? absolute.href : `${absolute.pathname}${absolute.search}${absolute.hash}`;
}

/** Query parameters for libraries that construct their own WebSocket URL. */
export function sensitiveAccountQueryParameters(): Record<string, string> {
  return accountBinding ? { [ACCOUNT_BINDING_QUERY]: accountBinding } : {};
}

/** Bind later protected requests to the web session that answered `whoami`. */
export const setSensitiveAccountBinding = (binding: string | undefined) => {
  accountBinding = binding?.startsWith("session:") ? binding : undefined;
};

/** Stop protected requests from using a binding that no longer owns this tab. */
export const clearSensitiveAccountBinding = () => {
  accountBinding = undefined;
};

/** Account storage owns the in-memory reset that precedes app cleanup. */
export function registerSensitiveStateResetter(resetter: () => void) {
  sensitiveStateResetter = resetter;
}

/** Add account-owned UI state to the mandatory synchronous cleanup pass. */
export function registerSensitiveStateCleanup(cleanup: () => void) {
  sensitiveStateCleanups.add(cleanup);
  return () => void sensitiveStateCleanups.delete(cleanup);
}

/** Clear every registered store, without one broken store preserving the rest. */
export function resetSensitiveUiState() {
  let failure: unknown;
  let failed = false;
  for (const cleanup of sensitiveStateCleanups) {
    try {
      cleanup();
    } catch (error) {
      if (!failed) failure = error;
      failed = true;
    }
  }
  if (failed) throw failure;
}

/**
 * Install the one app-level handler for this browser tab. A later createApp
 * replaces an earlier test or app instance; stale disposers cannot remove it.
 */
export function registerAccountInvalidationHandler(handler: () => void) {
  accountInvalidationHandler = handler;
  return () => {
    if (accountInvalidationHandler === handler) accountInvalidationHandler = undefined;
  };
}

/** Run app cleanup after account storage has already cleared its own state. */
export function notifySensitiveAccountInvalidated() {
  accountInvalidationHandler?.();
}

/** A hint or server refusal proved that this tab may no longer own its cookie. */
export function invalidateSensitiveAccount() {
  invalidateSensitiveStateLeases();
  clearSensitiveAccountBinding();
  let failure: unknown;
  let failed = false;
  for (const cleanup of [sensitiveStateResetter, notifySensitiveAccountInvalidated]) {
    try {
      cleanup?.();
    } catch (error) {
      if (!failed) failure = error;
      failed = true;
    }
  }
  if (failed) throw failure;
}
