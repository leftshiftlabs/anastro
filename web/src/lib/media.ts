/** What a file shows as besides text: its kind and MIME type, by its extension (T3 Code's image, audio, video and PDF previews). */
export type Media = { kind: "image" | "audio" | "video" | "pdf"; mime: string };

const TYPES: Record<string, Media> = {
  png: { kind: "image", mime: "image/png" },
  jpg: { kind: "image", mime: "image/jpeg" },
  jpeg: { kind: "image", mime: "image/jpeg" },
  gif: { kind: "image", mime: "image/gif" },
  webp: { kind: "image", mime: "image/webp" },
  avif: { kind: "image", mime: "image/avif" },
  bmp: { kind: "image", mime: "image/bmp" },
  ico: { kind: "image", mime: "image/x-icon" },
  svg: { kind: "image", mime: "image/svg+xml" },
  mp3: { kind: "audio", mime: "audio/mpeg" },
  wav: { kind: "audio", mime: "audio/wav" },
  ogg: { kind: "audio", mime: "audio/ogg" },
  oga: { kind: "audio", mime: "audio/ogg" },
  opus: { kind: "audio", mime: "audio/ogg" },
  m4a: { kind: "audio", mime: "audio/mp4" },
  aac: { kind: "audio", mime: "audio/aac" },
  flac: { kind: "audio", mime: "audio/flac" },
  mp4: { kind: "video", mime: "video/mp4" },
  m4v: { kind: "video", mime: "video/mp4" },
  webm: { kind: "video", mime: "video/webm" },
  ogv: { kind: "video", mime: "video/ogg" },
  mov: { kind: "video", mime: "video/quicktime" },
  pdf: { kind: "pdf", mime: "application/pdf" },
};

export function mediaOf(path: string): Media | undefined {
  const ext = /\.([^./]+)$/.exec(path)?.[1]?.toLowerCase();
  return ext ? TYPES[ext] : undefined;
}

/** The most of a file `/files` returns (16 MiB): media is read whole, or not shown. */
export const MEDIA_LIMIT = 16 << 20;

/** Base64 as a blob of the given type, so it's shown as that and never sniffed as anything else. */
export function base64Blob(base64: string, mime: string): Blob {
  const raw = atob(base64);
  return new Blob([Uint8Array.from(raw, (c) => c.charCodeAt(0))], { type: mime });
}
