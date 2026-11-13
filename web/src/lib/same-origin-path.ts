const BASE = "https://same-origin.invalid";
const MAX_LENGTH = 512;

/** Parse and normalize an absolute path on the current origin. */
export function sameOriginPath(raw: string, fallback = "/"): string {
  return parse(raw) ?? parse(fallback) ?? "/";
}

function parse(raw: string): string | undefined {
  if (
    raw.length === 0 ||
    raw.length > MAX_LENGTH ||
    raw[0] !== "/" ||
    raw[1] === "/" ||
    raw[1] === "\\" ||
    /[\\\s\u0000-\u001f\u007f]/u.test(raw) ||
    ambiguousEncoding(raw)
  ) {
    return undefined;
  }
  try {
    const parsed = new URL(raw, BASE);
    if (parsed.origin !== BASE || parsed.username || parsed.password) return undefined;
    const normalized = `${parsed.pathname}${parsed.search}${parsed.hash}`;
    if (normalized[1] === "/" || normalized[1] === "\\") return undefined;
    return normalized;
  } catch {
    return undefined;
  }
}

function ambiguousEncoding(raw: string): boolean {
  for (let i = 0; i < raw.length; i += 1) {
    if (raw[i] !== "%") continue;
    const encoded = raw.slice(i + 1, i + 3);
    if (!/^[0-9a-f]{2}$/iu.test(encoded)) return true;
    const byte = Number.parseInt(encoded, 16);
    if (byte === 0x25 || byte === 0x2f || byte === 0x5c || byte <= 0x20 || byte === 0x7f) return true;
    i += 2;
  }
  return false;
}
