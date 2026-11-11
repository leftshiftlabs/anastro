// T3 Code's image compression (MIT; see THIRD_PARTY_NOTICES.md): lib/imageCompression.ts.
// An image attached to a message is fitted to 2000 pixels on its longest
// edge, and re-encoded until it fits what a message may carry.

/** T3 Code's IMAGE_ATTACHMENT_MAX_EDGE. */
export const MAX_EDGE = 2000;
const QUALITY_STEPS = [0.92, 0.85, 0.78, 0.68];
const SCALE_STEPS = [0.75, 0.55];

/** An image's size fitted within `max` on its longest edge, never larger than it is. */
export function fitEdge(width: number, height: number, max = MAX_EDGE): { width: number; height: number } {
  const scale = Math.min(1, max / Math.max(width, height));
  return { width: Math.max(1, Math.round(width * scale)), height: Math.max(1, Math.round(height * scale)) };
}

function encode(bitmap: ImageBitmap, width: number, height: number, type: string, quality?: number): Promise<Blob | null> {
  const canvas = document.createElement("canvas");
  canvas.width = width;
  canvas.height = height;
  const context = canvas.getContext("2d");
  if (!context) return Promise.resolve(null);
  context.drawImage(bitmap, 0, 0, width, height);
  return new Promise((resolve) => canvas.toBlob(resolve, type, quality));
}

const renamed = (name: string, type: string) => (type === "image/jpeg" ? `${name.replace(/\.[^.]+$/, "") || "image"}.jpg` : name);

/**
 * `file` fitted and re-encoded to `maxBytes` or less: at its own type, then
 * as JPEG at falling quality, then smaller. Unchanged when it's within both
 * already; null when it isn't a still image this browser can redraw, or
 * nothing fits.
 */
export async function compressImage(file: File, maxBytes: number): Promise<File | null> {
  if (!/^image\/(?:png|jpeg|webp)$/.test(file.type) || typeof createImageBitmap === "undefined") return null;
  const bitmap = await createImageBitmap(file).catch(() => null);
  if (!bitmap) return null;
  try {
    const fit = fitEdge(bitmap.width, bitmap.height);
    if (fit.width === bitmap.width && fit.height === bitmap.height && file.size <= maxBytes) return file;
    const attempts: [number, string, number | undefined][] = [
      [1, file.type, file.type === "image/png" ? undefined : QUALITY_STEPS[0]],
      ...QUALITY_STEPS.map((q): [number, string, number] => [1, "image/jpeg", q]),
      ...SCALE_STEPS.map((s): [number, string, number] => [s, "image/jpeg", QUALITY_STEPS.at(-1)!]),
    ];
    for (const [scale, type, quality] of attempts) {
      const blob = await encode(bitmap, Math.round(fit.width * scale), Math.round(fit.height * scale), type, quality);
      if (blob && blob.size <= maxBytes) return new File([blob], renamed(file.name, blob.type || type), { type: blob.type || type });
    }
    return null;
  } finally {
    bitmap.close?.();
  }
}
