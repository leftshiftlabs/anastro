let generation = 0;
let sensitiveStateResetter: (() => void) | undefined;
let accountInvalidationHandler: (() => void) | undefined;
const sensitiveStateCleanups = new Set<() => void>();

/** Capture before account-owned asynchronous work. */
export const sensitiveStateLease = () => generation;

/** Check that logout or an identity change has not crossed the work. */
export const sensitiveStateLeaseIsCurrent = (lease: number) => lease === generation;

/** Invalidate work started for the previous authenticated account. */
export const invalidateSensitiveStateLeases = () => {
  generation++;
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

/** Another tab or a sign-out changed who this tab is signed in as. */
export function invalidateSensitiveAccount() {
  invalidateSensitiveStateLeases();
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
