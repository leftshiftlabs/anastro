// Attachments on a message (§14.6), as the model and the log see them. apid has
// checked their types and sizes. A message with attachments is a user message
// whose content is a list: the message's own text first (empty when there is
// none, which pi-ai leaves out of the request), then a text part per text file,
// a fenced block headed by its name, then an image part per image.
import type { UserInput } from "@earendil-works/pi-durable";

export type Attachment = { name: string; media_type: string; data: string };

export const IMAGE_TYPES = new Set(["image/png", "image/jpeg", "image/gif", "image/webp"]);

export function content(message: string, attachments: readonly Attachment[] | undefined): UserInput {
  if (attachments === undefined || attachments.length === 0) return message;
  const files = attachments.filter((a) => !IMAGE_TYPES.has(a.media_type));
  const images = attachments.filter((a) => IMAGE_TYPES.has(a.media_type));
  return [
    { type: "text", text: message },
    ...files.map((f) => ({ type: "text" as const, text: fenced(f.name, Buffer.from(f.data, "base64").toString("utf8")) })),
    ...images.map((i) => ({ type: "image" as const, data: i.data, mimeType: i.media_type })),
  ];
}

export type AttachmentName = { name: string; media_type: string };

/**
 * A queued message edited (§14.6): `message` for its text, the attachments of `names` (what its queue entry shows, in
 * order) at `keep` (all by default), then `add`. Returns its new content and what its queue entry shows now.
 */
export function edited(
  input: UserInput,
  names: readonly AttachmentName[],
  edit: { message?: string; keep?: readonly number[]; add?: readonly Attachment[] },
): { content: UserInput; names: AttachmentName[] } {
  const parts = typeof input === "string" ? [] : input.slice(1);
  const nFiles = names.filter((n) => !IMAGE_TYPES.has(n.media_type)).length;
  const keep = new Set(edit.keep ?? names.map((_, i) => i));
  const files: Exclude<UserInput, string> = [];
  const images: Exclude<UserInput, string> = [];
  const kept: AttachmentName[] = [];
  let [file, image] = [0, 0];
  names.forEach((n, i) => {
    const isImage = IMAGE_TYPES.has(n.media_type);
    const part = isImage ? parts[nFiles + image++] : parts[file++];
    if (!keep.has(i) || part === undefined) return;
    (isImage ? images : files).push(part);
    kept.push(n);
  });
  const add = content("", edit.add);
  const added = typeof add === "string" ? [] : add.slice(1);
  const addedFiles = added.filter((p) => p.type === "text");
  const addedImages = added.filter((p) => p.type === "image");
  const text = edit.message ?? messageText(input);
  const all = [...files, ...addedFiles, ...images, ...addedImages];
  return {
    content: all.length === 0 ? text : [{ type: "text", text }, ...all],
    names: [...kept, ...(edit.add ?? []).map((a) => ({ name: a.name, media_type: a.media_type }))],
  };
}

/** `name`, then the text in a fence longer than any run of backticks in it. */
export function fenced(name: string, text: string): string {
  const longest = Math.max(0, ...[...text.matchAll(/`+/g)].map((m) => m[0].length));
  const fence = "`".repeat(Math.max(3, longest + 1));
  return `${name}\n${fence}\n${text}${text.endsWith("\n") ? "" : "\n"}${fence}`;
}

/** The message's own text: the content itself, or its first part. */
export function messageText(input: UserInput | undefined): string {
  if (input === undefined) return "";
  if (typeof input === "string") return input;
  const first = input[0];
  return first?.type === "text" ? first.text : "";
}
