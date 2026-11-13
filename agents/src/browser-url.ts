/** The only URLs a browser tool may load. `about:blank` is reserved for Chromium startup. */
export class UnsafeNavigationError extends Error {}

export function navigationUrl(value: string, allowBlank = false): string {
  if (/[\u0000-\u001f\u007f]/.test(value)) throw unsafeUrl();
  let parsed: URL;
  try {
    parsed = new URL(value);
  } catch {
    throw unsafeUrl();
  }
  if (allowBlank && parsed.href === "about:blank") return parsed.href;
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") throw unsafeUrl();
  return parsed.href;
}

export function isNavigationUrl(value: string, allowBlank = false): boolean {
  try {
    navigationUrl(value, allowBlank);
    return true;
  } catch {
    return false;
  }
}

function unsafeUrl(): UnsafeNavigationError {
  return new UnsafeNavigationError("blocked browser URL: only http:// and https:// destinations are allowed");
}
