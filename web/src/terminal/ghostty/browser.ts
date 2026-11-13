export const isMacPlatform = (platform: string) => /mac|iphone|ipad|ipod/i.test(platform);

export const US_SHIFTED_TO_UNSHIFTED_KEYS: ReadonlyMap<string, string> = new Map([
  ["!", "1"], ["@", "2"], ["#", "3"], ["$", "4"], ["%", "5"],
  ["^", "6"], ["&", "7"], ["*", "8"], ["(", "9"], [")", "0"],
  ["~", "`"], ["_", "-"], ["+", "="], ["{", "["], ["}", "]"],
  ["|", "\\"], [":", ";"], ['"', "'"], ["<", ","], [">", "."], ["?", "/"],
]);

export function isMonospaceFamily(family: string): boolean {
  const context = document.createElement("canvas").getContext("2d");
  if (!context) return true;
  for (const variant of ["normal 400", "normal 700", "italic 400", "italic 700"]) {
    context.font = `${variant} 32px ${family}, monospace`;
    const widths = [..."iMW0@#. "].map((glyph) => context.measureText(glyph).width);
    if (widths.some((width) => width > 0 && Math.abs(width - widths[0]) > 0.01)) return false;
  }
  return true;
}

export function observeResize(element: Element, callback: () => void): () => void {
  if (typeof ResizeObserver === "undefined") return () => {};
  const observer = new ResizeObserver(callback);
  observer.observe(element);
  return () => observer.disconnect();
}
