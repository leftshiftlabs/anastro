let generation = 0;

/** Capture before account-owned asynchronous work. */
export const sensitiveStateLease = () => generation;

/** Check that logout or an identity change has not crossed the work. */
export const sensitiveStateLeaseIsCurrent = (lease: number) => lease === generation;

/** Invalidate work started for the previous authenticated account. */
export const invalidateSensitiveStateLeases = () => {
  generation++;
};
