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
